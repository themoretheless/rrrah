use crate::{
    DecodeRequest,
    raster::{MAX_RASTER_BYTES, RasterDecodeError, decode_raster_bytes},
};
use rrrah_core::DecodedRaster;
use std::io::{Cursor, Read};
pub(crate) fn has_magic(bytes: &[u8]) -> bool {
    zip_mime_magic(bytes, b"image/openraster")
}
pub(crate) fn zip_mime_magic(bytes: &[u8], mime: &[u8]) -> bool {
    if bytes.len() < 30 || !bytes.starts_with(b"PK\x03\x04") || bytes[8..10] != [0, 0] {
        return false;
    }
    let name = usize::from(u16::from_le_bytes([bytes[26], bytes[27]]));
    let extra = usize::from(u16::from_le_bytes([bytes[28], bytes[29]]));
    name == 8
        && bytes.get(30..38) == Some(b"mimetype")
        && bytes.get(38 + extra..38 + extra + mime.len()) == Some(mime)
}
const MAX_ZIP_ENTRIES: usize = 65536;
const MAX_ZIP_DIRECTORY_BYTES: usize = 16 * 1024 * 1024;
const MAX_ZIP_NAME_BYTES: usize = 4 * 1024 * 1024;

fn invalid(s: impl ToString) -> RasterDecodeError {
    RasterDecodeError::InvalidOra(s.to_string())
}

pub(crate) fn preflight_zip_directory(bytes: &[u8]) -> Result<usize, &'static str> {
    let start = bytes.len().saturating_sub(22 + 65535);
    let end = bytes
        .len()
        .checked_sub(22)
        .ok_or("missing ZIP central directory")?;
    let footer = (start..=end)
        .rev()
        .find(|&p| {
            bytes[p..p + 4] == *b"PK\x05\x06"
                && p + 22 + usize::from(u16::from_le_bytes([bytes[p + 20], bytes[p + 21]])) == bytes.len()
        })
        .ok_or("missing ZIP central directory")?;
    let u16_at = |p| usize::from(u16::from_le_bytes([bytes[p], bytes[p + 1]]));
    let u32_at = |p| u32::from_le_bytes(bytes[p..p + 4].try_into().unwrap());
    let count = u16_at(footer + 10);
    if u16_at(footer + 4) != 0
        || u16_at(footer + 6) != 0
        || u16_at(footer + 8) != count
        || count == 0
        || count > MAX_ZIP_ENTRIES
    {
        return Err("unsupported ZIP disk or entry count");
    }
    let directory_bytes = usize::try_from(u32_at(footer + 12)).map_err(|_| "ZIP directory overflow")?;
    let directory_start = usize::try_from(u32_at(footer + 16)).map_err(|_| "ZIP directory overflow")?;
    if directory_bytes > MAX_ZIP_DIRECTORY_BYTES
        || directory_start.checked_add(directory_bytes) != Some(footer)
    {
        return Err("unsupported ZIP directory extent or ZIP64");
    }
    Ok(count)
}

pub(crate) fn inspect_unique_names(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    expected_count: usize,
    request: &DecodeRequest,
) -> Result<std::collections::HashSet<String>, RasterDecodeError> {
    if archive.len() != expected_count {
        return Err(invalid("ZIP directory count mismatch"));
    }
    let mut names = std::collections::HashSet::with_capacity(expected_count.min(256));
    let mut total_name_bytes = 0usize;
    for i in 0..expected_count {
        if i % 256 == 0 {
            request.check_cancelled()?;
        }
        let entry = archive.by_index_raw(i).map_err(invalid)?;
        let name = std::str::from_utf8(entry.name_raw()).map_err(|_| invalid("non-UTF8 ZIP entry name"))?;
        total_name_bytes = total_name_bytes.saturating_add(name.len());
        if total_name_bytes > MAX_ZIP_NAME_BYTES {
            return Err(invalid("ZIP entry names exceed metadata limit"));
        }
        if !names.insert(name.to_owned()) {
            return Err(invalid("duplicate ZIP entry"));
        }
    }
    Ok(names)
}

pub(crate) fn read_entry(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
    limit: u64,
    request: &DecodeRequest,
) -> Result<crate::bounded_io::SourceBuffer, RasterDecodeError> {
    request.check_cancelled()?;
    let mut entry = archive.by_name(name).map_err(invalid)?;
    if !matches!(
        entry.compression(),
        zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
    ) {
        return Err(invalid("unsupported ZIP compression"));
    }
    let declared = entry.size();
    if declared > limit {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    let declared_len = usize::try_from(declared).map_err(|_| RasterDecodeError::OutputTooLarge)?;
    if let Some(budget) = &request.memory_budget {
        let mut reservation = budget.try_reserve(0).map_err(crate::DecodeError::from)?;
        // Never preallocate multi-hundred-MiB buffers from an untrusted header
        // before compressed bytes are actually inflated.
        let initial = declared_len.min(65536);
        let mut out = Vec::new();
        if initial > 0 {
            reservation
                .ensure_bytes(initial as u64)
                .map_err(crate::DecodeError::from)?;
            out.try_reserve_exact(initial)
                .map_err(|_| RasterDecodeError::OutputTooLarge)?;
            reservation
                .ensure_bytes(out.capacity() as u64)
                .map_err(crate::DecodeError::from)?;
        }
        let mut buffer = [0_u8; 65536];
        loop {
            request.check_cancelled()?;
            let n = entry.read(&mut buffer).map_err(invalid)?;
            if n == 0 {
                break;
            }
            let next_len = out.len().saturating_add(n);
            if next_len > declared_len || (next_len as u64) > limit {
                return Err(invalid("ZIP entry length mismatch"));
            }
            if next_len > out.capacity() {
                let target_cap = next_len
                    .checked_next_power_of_two()
                    .unwrap_or(declared_len)
                    .min(declared_len);
                reservation
                    .ensure_bytes(target_cap as u64)
                    .map_err(crate::DecodeError::from)?;
                out.try_reserve_exact(target_cap - out.len())
                    .map_err(|_| RasterDecodeError::OutputTooLarge)?;
                reservation
                    .ensure_bytes(out.capacity() as u64)
                    .map_err(crate::DecodeError::from)?;
            }
            out.extend_from_slice(&buffer[..n]);
        }
        request.check_cancelled()?;
        if out.len() != declared_len {
            return Err(invalid("ZIP entry length mismatch"));
        }
        let shared = reservation.try_adopt(out).map_err(crate::DecodeError::from)?;
        return Ok(crate::bounded_io::SourceBuffer::Shared(shared));
    }
    let mut out = Vec::new();
    let mut buffer = [0; 65536];
    loop {
        request.check_cancelled()?;
        let n = entry.read(&mut buffer).map_err(invalid)?;
        if n == 0 {
            break;
        }
        if out.len() as u64 + n as u64 > limit || out.len() + n > declared_len {
            return Err(RasterDecodeError::OutputTooLarge);
        }
        out.try_reserve(n)
            .map_err(|_| RasterDecodeError::OutputTooLarge)?;
        out.extend_from_slice(&buffer[..n]);
    }
    if out.len() != declared_len {
        return Err(invalid("ZIP entry length mismatch"));
    }
    Ok(crate::bounded_io::SourceBuffer::Legacy(out))
}
pub(crate) fn decode(bytes: &[u8], request: &DecodeRequest) -> Result<DecodedRaster, RasterDecodeError> {
    request.check_cancelled()?;
    let expected_count = preflight_zip_directory(bytes).map_err(invalid)?;
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(invalid)?;
    {
        let first = archive.by_index_raw(0).map_err(invalid)?;
        if first.name_raw() != b"mimetype" || first.compression() != zip::CompressionMethod::Stored {
            return Err(invalid("first entry must be stored mimetype"));
        }
    }
    let _names = inspect_unique_names(&mut archive, expected_count, request)?;
    if read_entry(&mut archive, "mimetype", 64, request)?.as_ref() != b"image/openraster" {
        return Err(invalid("incorrect mimetype"));
    }
    let stack = read_entry(&mut archive, "stack.xml", 4 * 1024 * 1024, request)?;
    let stack = std::str::from_utf8(&stack).map_err(invalid)?;
    let doc = rrrah_vector::roxmltree::Document::parse(stack).map_err(invalid)?;
    let image = doc.root_element();
    if image.tag_name().name() != "image" {
        return Err(invalid("stack root is not image"));
    }
    let dimension = |name| {
        image
            .attribute(name)
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| *v > 0)
            .ok_or_else(|| invalid("invalid stack canvas dimensions"))
    };
    let (width, height) = (dimension("w")?, dimension("h")?);
    if u64::from(width) * u64::from(height) > MAX_RASTER_BYTES / 8 {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    let merged = read_entry(&mut archive, "mergedimage.png", MAX_RASTER_BYTES, request)?;
    if !merged.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(invalid("merged image must be PNG"));
    }
    let frame = decode_raster_bytes(merged, request)?;
    if (frame.width(), frame.height()) != (width, height) {
        return Err(invalid("merged image dimensions disagree with canvas"));
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn archive(mime: &str, width: u32, include_merged: bool) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("mimetype", options).unwrap();
        writer.write_all(mime.as_bytes()).unwrap();
        writer.start_file("stack.xml", options).unwrap();
        writer
            .write_all(format!("<image version='0.0.6' w='{width}' h='16'><stack/></image>").as_bytes())
            .unwrap();
        if include_merged {
            writer.start_file("mergedimage.png", options).unwrap();
            writer
                .write_all(include_bytes!("../../../tests/fixtures/raster/pattern.png"))
                .unwrap();
        }
        writer.finish().unwrap().into_inner()
    }
    #[test]
    fn ora_and_kra_managed_source_and_expansion_preserve_pixels_and_profiles() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        for name in [
            "pattern.png.ora",
            "pattern.png.kra",
            "pattern.profiled.png.ora",
            "pattern.profiled.png.kra",
        ] {
            let path = root.join(name);
            let reference = crate::decode_raster_file(&path).unwrap();
            let source_bytes = std::fs::metadata(&path).unwrap().len();
            let budget = rrrah_core::MemoryBudget::new(1024 * 1024);
            let mut request = DecodeRequest::new(path);
            request.memory_budget = Some(budget.clone());
            let actual = crate::decode_raster(&request).unwrap();
            assert_eq!(
                (actual.width(), actual.height()),
                (reference.width(), reference.height())
            );
            assert_eq!(actual.color_space(), reference.color_space());
            let (rrrah_core::RasterPixels::Rgba8(a), rrrah_core::RasterPixels::Rgba8(b)) =
                (actual.pixels(), reference.pixels())
            else {
                panic!("archive pixel precision changed");
            };
            assert_eq!(a, b);
            assert!(budget.peak() > source_bytes);
            assert!(a.is_managed());
            assert_eq!(budget.used(), actual.capacity_bytes());
            drop(actual);
            assert_eq!(budget.used(), 0);
            let tight = rrrah_core::MemoryBudget::new(source_bytes);
            request.memory_budget = Some(tight.clone());
            assert!(matches!(
                crate::decode_raster(&request),
                Err(RasterDecodeError::Source(crate::DecodeError::Memory(_)))
            ));
            assert_eq!(tight.used(), 0);
        }
    }

    #[test]
    fn expanded_member_holds_budget_until_drop_and_rejects_overcommit() {
        let bytes = archive("image/openraster", 16, true);
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes.as_slice())).unwrap();
        let expected = include_bytes!("../../../tests/fixtures/raster/pattern.png");
        let budget = rrrah_core::MemoryBudget::new(expected.len() as u64);
        let mut request = DecodeRequest::new("unused.ora");
        request.memory_budget = Some(budget.clone());
        let member = read_entry(&mut zip, "mergedimage.png", MAX_RASTER_BYTES, &request).unwrap();
        assert_eq!(member.as_ref(), expected);
        assert_eq!(budget.used(), expected.len() as u64);
        assert!(matches!(
            read_entry(&mut zip, "mergedimage.png", MAX_RASTER_BYTES, &request),
            Err(RasterDecodeError::Source(crate::DecodeError::Memory(_)))
        ));
        assert_eq!(budget.used(), expected.len() as u64);
        drop(member);
        assert_eq!(budget.used(), 0);
        drop(read_entry(&mut zip, "mergedimage.png", MAX_RASTER_BYTES, &request).unwrap());
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn invalid_mime_canvas_and_missing_composition_are_rejected() {
        for bytes in [
            archive("image/openraster\n", 16, true),
            archive("image/openraster", 15, true),
            archive("image/openraster", 16, false),
        ] {
            assert!(matches!(
                decode(&bytes, &DecodeRequest::new("unused.ora")),
                Err(RasterDecodeError::InvalidOra(_))
            ));
        }
    }
    #[test]
    fn decompression_limit_is_enforced_before_read() {
        let bytes = archive("image/openraster", 16, true);
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes.as_slice())).unwrap();
        assert!(matches!(
            read_entry(&mut archive, "mergedimage.png", 8, &DecodeRequest::new("unused")),
            Err(RasterDecodeError::OutputTooLarge)
        ));
    }
    #[test]
    fn embedded_icc_is_preserved_for_display() {
        let frame = decode(
            include_bytes!("../../../tests/fixtures/raster/pattern.profiled.png.ora"),
            &DecodeRequest::new("unused.ora"),
        )
        .unwrap();
        assert!(matches!(
            frame.color_space(),
            rrrah_core::RasterColorSpace::Icc(_)
        ));
        assert!(crate::prepare_raster_for_display(&frame).is_ok());
    }
}
