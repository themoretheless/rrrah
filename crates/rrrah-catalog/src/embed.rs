//! Embeds the XMP packet into containers where that is safe.
//!
//! Only containers with a documented, byte-addressable metadata slot are
//! touched: JPEG (APP1 segment carrying the XMP signature) and PNG (`iTXt`
//! chunk with the `XML:com.adobe.xmp` keyword). Camera RAW, HEIC/AVIF and
//! TIFF/DNG are deliberately refused — the caller keeps using a sidecar there.
//!
//! The file is rebuilt around the metadata slot only: every other segment,
//! chunk and entropy-coded byte is copied verbatim.

use std::{fs, io::Read, ops::Range, path::Path};

use crate::{
    error::{CatalogError, io_error},
    tags::TagSet,
    xmp,
};

const XMP_SIGNATURE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const PNG_SIGNATURE: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const PNG_XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";
/// APP1 payload limit is 65533 bytes, minus the 29-byte XMP signature.
const MAX_JPEG_PACKET: usize = 65_533 - 29;
const MAX_EMBED_BYTES: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedOutcome {
    Embedded {
        bytes: u64,
    },
    /// The file already carried exactly this packet.
    Unchanged,
    /// Container has no safe slot; the caller should write a sidecar.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedError {
    /// A container the writer understands, but the requested packet is too
    /// large for its metadata slot.
    TooLarge {
        limit: usize,
        actual: usize,
    },
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    Jpeg,
    Png,
}

/// Embeds tags into `path` when the container supports it. The packet is
/// merged with an existing embedded packet first, so foreign properties and
/// keywords survive.
pub fn embed(path: &Path, tags: &TagSet) -> Result<EmbedOutcome, CatalogError> {
    let Some(container) = sniff(path)? else {
        return Ok(EmbedOutcome::Unsupported);
    };
    let bytes = read_bounded(path)?;
    let (rendered, changed) = match container {
        Container::Jpeg => render_jpeg(&bytes, tags),
        Container::Png => render_png(&bytes, tags),
    }
    .map_err(|error| CatalogError::Invalid(format!("{}: {error:?}", path.display())))?;
    if !changed {
        return Ok(EmbedOutcome::Unchanged);
    }
    crate::fsutil::write_atomic(path, &rendered, "embed")?;
    Ok(EmbedOutcome::Embedded {
        bytes: u64::try_from(rendered.len()).unwrap_or(u64::MAX),
    })
}

/// True when [`embed`] would consider this file.
pub fn is_supported(path: &Path) -> Result<bool, CatalogError> {
    Ok(sniff(path)?.is_some())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, CatalogError> {
    let metadata = fs::metadata(path).map_err(|error| io_error("inspect image", path, error))?;
    if metadata.len() > MAX_EMBED_BYTES {
        return Err(CatalogError::Invalid(format!(
            "image {} exceeds {MAX_EMBED_BYTES} bytes",
            path.display()
        )));
    }
    fs::read(path).map_err(|error| io_error("read image", path, error))
}

fn sniff(path: &Path) -> Result<Option<Container>, CatalogError> {
    let mut file = fs::File::open(path).map_err(|error| io_error("open image", path, error))?;
    let mut header = [0u8; 16];
    let read = file
        .read(&mut header)
        .map_err(|error| io_error("read image header", path, error))?;
    let header = &header[..read];
    if header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(Some(Container::Jpeg));
    }
    if header.starts_with(PNG_SIGNATURE) {
        return Ok(Some(Container::Png));
    }
    Ok(None)
}

#[derive(Debug, Clone)]
struct JpegSegment {
    marker: u8,
    end: usize,
    payload_start: usize,
}

fn jpeg_segments(bytes: &[u8]) -> Result<Vec<JpegSegment>, EmbedError> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err(EmbedError::Invalid("not a JPEG (missing SOI)".into()));
    }
    let mut segments = Vec::new();
    let mut offset = 2usize;
    while offset + 1 < bytes.len() {
        if bytes[offset] != 0xFF {
            return Err(EmbedError::Invalid(format!("JPEG marker expected at {offset}")));
        }
        if bytes[offset + 1] == 0xFF {
            offset += 1;
            continue;
        }
        let marker = bytes[offset + 1];
        if marker == 0xD9 {
            segments.push(JpegSegment {
                marker,
                end: offset + 2,
                payload_start: offset + 2,
            });
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD7) {
            segments.push(JpegSegment {
                marker,
                end: offset + 2,
                payload_start: offset + 2,
            });
            offset += 2;
            continue;
        }
        if offset + 4 > bytes.len() {
            break;
        }
        let length = usize::from(u16::from_be_bytes([bytes[offset + 2], bytes[offset + 3]]));
        if length < 2 {
            return Err(EmbedError::Invalid("JPEG segment length < 2".into()));
        }
        let end = offset + 2 + length;
        if end > bytes.len() {
            return Err(EmbedError::Invalid("JPEG segment overruns the file".into()));
        }
        segments.push(JpegSegment {
            marker,
            end,
            payload_start: offset + 4,
        });
        offset = end;
        if marker == 0xDA {
            // Start of scan: the rest is entropy-coded data.
            break;
        }
    }
    Ok(segments)
}

fn jpeg_packet_range(bytes: &[u8], segments: &[JpegSegment]) -> Option<Range<usize>> {
    segments.iter().find_map(|segment| {
        if segment.marker != 0xE1 {
            return None;
        }
        let payload = segment.payload_start;
        let end_of_signature = payload.checked_add(XMP_SIGNATURE.len())?;
        if bytes.get(payload..end_of_signature)? != XMP_SIGNATURE {
            return None;
        }
        Some(end_of_signature..segment.end)
    })
}

fn jpeg_insertion_offset(segments: &[JpegSegment], file_len: usize) -> usize {
    let mut insertion = 2.min(file_len);
    for segment in segments {
        if (0xE0..=0xEF).contains(&segment.marker) {
            insertion = segment.end;
        } else {
            break;
        }
    }
    insertion
}

fn render_jpeg(bytes: &[u8], tags: &TagSet) -> Result<(Vec<u8>, bool), EmbedError> {
    let segments = jpeg_segments(bytes)?;
    let packet_range = jpeg_packet_range(bytes, &segments);
    let existing = packet_range
        .clone()
        .and_then(|range| std::str::from_utf8(&bytes[range]).ok());
    if let Some(existing) = existing
        && xmp::packet_is_current(existing, tags).map_err(EmbedError::Invalid)?
    {
        return Ok((bytes.to_vec(), false));
    }
    let packet = xmp::render(tags, existing).map_err(EmbedError::Invalid)?;
    let segment = jpeg_xmp_segment(&packet)?;
    let mut output = Vec::with_capacity(bytes.len() + segment.len());
    match packet_range {
        Some(range) => {
            let segment_start = range.start - 4 - XMP_SIGNATURE.len();
            output.extend_from_slice(&bytes[..segment_start]);
            output.extend_from_slice(&segment);
            output.extend_from_slice(&bytes[range.end..]);
        }
        None => {
            let insertion = jpeg_insertion_offset(&segments, bytes.len());
            output.extend_from_slice(&bytes[..insertion]);
            output.extend_from_slice(&segment);
            output.extend_from_slice(&bytes[insertion..]);
        }
    }
    Ok((output, true))
}

fn jpeg_xmp_segment(packet: &str) -> Result<Vec<u8>, EmbedError> {
    if packet.len() > MAX_JPEG_PACKET {
        return Err(EmbedError::TooLarge {
            limit: MAX_JPEG_PACKET,
            actual: packet.len(),
        });
    }
    let payload_length = 2 + XMP_SIGNATURE.len() + packet.len();
    let length = u16::try_from(payload_length).map_err(|_| EmbedError::TooLarge {
        limit: MAX_JPEG_PACKET,
        actual: packet.len(),
    })?;
    let mut segment = Vec::with_capacity(2 + payload_length);
    segment.push(0xFF);
    segment.push(0xE1);
    segment.extend_from_slice(&length.to_be_bytes());
    segment.extend_from_slice(XMP_SIGNATURE);
    segment.extend_from_slice(packet.as_bytes());
    Ok(segment)
}

#[derive(Debug, Clone)]
struct PngChunk {
    kind: [u8; 4],
    start: usize,
    end: usize,
    data_start: usize,
    data_end: usize,
}

fn png_chunks(bytes: &[u8]) -> Result<Vec<PngChunk>, EmbedError> {
    if !bytes.starts_with(PNG_SIGNATURE) {
        return Err(EmbedError::Invalid("not a PNG (bad signature)".into()));
    }
    let mut chunks = Vec::new();
    let mut offset = PNG_SIGNATURE.len();
    while offset + 12 <= bytes.len() {
        let length = usize::try_from(u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]))
        .map_err(|_| EmbedError::Invalid("PNG chunk length".into()))?;
        let mut kind = [0u8; 4];
        kind.copy_from_slice(&bytes[offset + 4..offset + 8]);
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(length)
            .ok_or_else(|| EmbedError::Invalid("PNG chunk overflows".into()))?;
        let end = data_end
            .checked_add(4)
            .ok_or_else(|| EmbedError::Invalid("PNG chunk overflows".into()))?;
        if end > bytes.len() {
            return Err(EmbedError::Invalid("PNG chunk overruns the file".into()));
        }
        chunks.push(PngChunk {
            kind,
            start: offset,
            end,
            data_start,
            data_end,
        });
        offset = end;
        if kind == *b"IEND" {
            break;
        }
    }
    Ok(chunks)
}

fn itxt_text_range(data: &[u8]) -> Option<Range<usize>> {
    let keyword_end = data.iter().position(|byte| *byte == 0)?;
    let mut offset = keyword_end + 1;
    if data.len() < offset + 2 || data[offset] != 0 {
        // compressed or malformed iTXt: leave it alone
        return None;
    }
    offset += 2;
    let language_end = offset + data[offset..].iter().position(|byte| *byte == 0)?;
    offset = language_end + 1;
    let translated_end = offset + data[offset..].iter().position(|byte| *byte == 0)?;
    Some(translated_end + 1..data.len())
}

fn png_xmp_chunk<'a>(bytes: &[u8], chunks: &'a [PngChunk]) -> Option<&'a PngChunk> {
    chunks.iter().find(|chunk| {
        if chunk.kind != *b"iTXt" {
            return false;
        }
        let data = &bytes[chunk.data_start..chunk.data_end];
        data.starts_with(PNG_XMP_KEYWORD)
            && data.get(PNG_XMP_KEYWORD.len()) == Some(&0u8)
            && itxt_text_range(data).is_some()
    })
}

fn png_packet_range(bytes: &[u8], chunk: &PngChunk) -> Option<Range<usize>> {
    let data = &bytes[chunk.data_start..chunk.data_end];
    let text = itxt_text_range(data)?;
    Some(chunk.data_start + text.start..chunk.data_start + text.end)
}

fn render_png(bytes: &[u8], tags: &TagSet) -> Result<(Vec<u8>, bool), EmbedError> {
    let chunks = png_chunks(bytes)?;
    let xmp_chunk = png_xmp_chunk(bytes, &chunks).cloned();
    let packet_range = xmp_chunk
        .as_ref()
        .and_then(|chunk| png_packet_range(bytes, chunk));
    let existing = packet_range
        .clone()
        .and_then(|range| std::str::from_utf8(&bytes[range]).ok());
    if let Some(existing) = existing
        && xmp::packet_is_current(existing, tags).map_err(EmbedError::Invalid)?
    {
        return Ok((bytes.to_vec(), false));
    }
    let packet = xmp::render(tags, existing).map_err(EmbedError::Invalid)?;
    let chunk = png_itxt_chunk(&packet);
    let mut output = Vec::with_capacity(bytes.len() + chunk.len());
    match &xmp_chunk {
        Some(existing_chunk) => {
            output.extend_from_slice(&bytes[..existing_chunk.start]);
            output.extend_from_slice(&chunk);
            output.extend_from_slice(&bytes[existing_chunk.end..]);
        }
        None => {
            let insertion = chunks
                .iter()
                .find(|chunk| chunk.kind == *b"IDAT" || chunk.kind == *b"IEND")
                .map_or(bytes.len(), |chunk| chunk.start);
            output.extend_from_slice(&bytes[..insertion]);
            output.extend_from_slice(&chunk);
            output.extend_from_slice(&bytes[insertion..]);
        }
    }
    Ok((output, true))
}

fn png_itxt_chunk(packet: &str) -> Vec<u8> {
    let mut data = Vec::with_capacity(PNG_XMP_KEYWORD.len() + 5 + packet.len());
    data.extend_from_slice(PNG_XMP_KEYWORD);
    data.push(0);
    data.push(0); // compression flag: uncompressed
    data.push(0); // compression method
    data.push(0); // empty language tag
    data.push(0); // empty translated keyword
    data.extend_from_slice(packet.as_bytes());
    let mut chunk = Vec::with_capacity(data.len() + 12);
    chunk.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes());
    chunk.extend_from_slice(b"iTXt");
    chunk.extend_from_slice(&data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(b"iTXt");
    crc_input.extend_from_slice(&data);
    chunk.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    chunk
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        let mut value = index as u32;
        for _ in 0..8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
        }
        *entry = value;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc = table[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ExtendedColorType, ImageEncoder};

    use super::*;
    use crate::tags::ClearScope;

    fn tags(year: i32, city: &str, keyword: &str) -> TagSet {
        TagSet {
            date_original: Some(format!("{year}-05-17T09:30:00-04:00")),
            date_created: Some(format!("{year}-05-17T09:30:00-04:00")),
            gps: Some((41.6938, 44.8015)),
            location: Some(city.to_owned()),
            city: Some(city.to_owned()),
            state: None,
            country: Some("Georgia".to_owned()),
            country_code: Some("GE".to_owned()),
            flat_keywords: vec![year.to_string(), keyword.to_owned()],
            hierarchical: vec![format!("Year/{year}"), format!("Places/Georgia/{city}")],
            rating: Some(3),
            clear: ClearScope::none(),
        }
    }

    fn jpeg_bytes() -> Vec<u8> {
        let image: image::ImageBuffer<image::Rgb<u8>, Vec<u8>> =
            image::ImageBuffer::from_fn(32, 24, |x, y| image::Rgb([(x * 7) as u8, (y * 9) as u8, 128]));
        let mut cursor = Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, 80)
            .write_image(image.as_raw(), 32, 24, ExtendedColorType::Rgb8)
            .unwrap();
        cursor.into_inner()
    }

    fn png_bytes() -> Vec<u8> {
        let image: image::ImageBuffer<image::Rgba<u8>, Vec<u8>> =
            image::ImageBuffer::from_fn(16, 12, |x, y| {
                image::Rgba([(x * 9) as u8, (y * 11) as u8, 200, 255])
            });
        let mut cursor = Cursor::new(Vec::new());
        image::codecs::png::PngEncoder::new(&mut cursor)
            .write_image(image.as_raw(), 16, 12, ExtendedColorType::Rgba8)
            .unwrap();
        cursor.into_inner()
    }

    fn temp_image(directory: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = directory.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn jpeg_embedding_stays_decodable_and_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let path = temp_image(directory.path(), "photo.jpg", &jpeg_bytes());
        let outcome = embed(&path, &tags(2021, "Tbilisi", "sea")).unwrap();
        assert!(matches!(outcome, EmbedOutcome::Embedded { .. }), "{outcome:?}");
        let bytes = fs::read(&path).unwrap();
        assert!(
            bytes
                .windows(XMP_SIGNATURE.len())
                .any(|window| window == XMP_SIGNATURE)
        );
        assert!(
            bytes
                .windows(b"dc:subject".len())
                .any(|window| window == b"dc:subject")
        );
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
            .expect("decodes after embedding");
        assert_eq!((decoded.width(), decoded.height()), (32, 24));
        let segment = jpeg_segments(&bytes).unwrap();
        let xmp_index = segment
            .iter()
            .position(|segment| {
                segment.marker == 0xE1
                    && bytes.get(segment.payload_start..segment.payload_start + XMP_SIGNATURE.len())
                        == Some(XMP_SIGNATURE)
            })
            .expect("xmp segment");
        let app0_index = segment.iter().position(|segment| segment.marker == 0xE0);
        assert!(
            app0_index.is_none_or(|index| index < xmp_index),
            "XMP must follow the JFIF APP0 segment"
        );
        let first = fs::read(&path).unwrap();
        assert_eq!(
            embed(&path, &tags(2021, "Tbilisi", "sea")).unwrap(),
            EmbedOutcome::Unchanged
        );
        assert_eq!(
            first,
            fs::read(&path).unwrap(),
            "unchanged embed must not rewrite"
        );
    }

    #[test]
    fn png_embedding_uses_the_xmp_itxt_chunk() {
        let directory = tempfile::tempdir().unwrap();
        let path = temp_image(directory.path(), "photo.png", &png_bytes());
        let outcome = embed(&path, &tags(2019, "Batumi", "family")).unwrap();
        assert!(matches!(outcome, EmbedOutcome::Embedded { .. }), "{outcome:?}");
        let bytes = fs::read(&path).unwrap();
        assert!(
            bytes
                .windows(PNG_XMP_KEYWORD.len())
                .any(|window| window == PNG_XMP_KEYWORD)
        );
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .expect("decodes after embedding");
        assert_eq!((decoded.width(), decoded.height()), (16, 12));
        let chunks = png_chunks(&bytes).unwrap();
        let xmp = png_xmp_chunk(&bytes, &chunks).expect("iTXt XMP chunk");
        let idat = chunks.iter().find(|chunk| chunk.kind == *b"IDAT").unwrap();
        assert!(xmp.start < idat.start, "XMP iTXt must precede IDAT");
        assert_eq!(
            embed(&path, &tags(2019, "Batumi", "family")).unwrap(),
            EmbedOutcome::Unchanged
        );
    }

    #[test]
    fn reembedding_merges_with_the_packet_already_in_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = temp_image(directory.path(), "photo.jpg", &jpeg_bytes());
        embed(&path, &tags(2021, "Tbilisi", "first")).unwrap();
        embed(&path, &tags(2022, "Batumi", "second")).unwrap();
        let bytes = fs::read(&path).unwrap();
        let segment = jpeg_segments(&bytes).unwrap();
        let range = jpeg_packet_range(&bytes, &segment).unwrap();
        let packet = std::str::from_utf8(&bytes[range]).unwrap();
        assert!(packet.contains("first"), "old keyword kept: {packet}");
        assert!(packet.contains("second"), "new keyword added: {packet}");
        assert!(packet.contains("Year|2022"), "{packet}");
        assert!(
            packet.contains("<photoshop:City>Batumi</photoshop:City>"),
            "{packet}"
        );
        // Keywords are unioned by design, so the old place stays visible as a
        // historical tag while the scalar city is replaced.
        assert!(packet.contains("Tbilisi"), "{packet}");
    }

    #[test]
    fn oversized_packet_is_refused_without_touching_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = temp_image(directory.path(), "photo.jpg", &jpeg_bytes());
        let before = fs::read(&path).unwrap();
        let huge = "x".repeat(70_000);
        let error = embed(&path, &tags(2021, "Tbilisi", &huge))
            .unwrap_err()
            .to_string();
        assert!(error.contains("TooLarge"), "{error}");
        assert_eq!(before, fs::read(&path).unwrap());
    }

    #[test]
    fn unsupported_containers_report_rather_than_guess() {
        let directory = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("photo.heic", b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00".to_vec()),
            ("photo.cr3", b"\x00\x00\x00\x18ftypcrx \x00\x00\x00\x00".to_vec()),
            ("notes.txt", b"plain text".to_vec()),
        ] {
            let path = temp_image(directory.path(), name, &bytes);
            assert!(!is_supported(&path).unwrap(), "{name}");
            assert_eq!(
                embed(&path, &tags(2021, "Tbilisi", "sea")).unwrap(),
                EmbedOutcome::Unsupported
            );
            assert_eq!(fs::read(&path).unwrap(), bytes, "{name} must be untouched");
        }
    }

    #[test]
    fn missing_file_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing.jpg");
        assert!(embed(&path, &tags(2021, "Tbilisi", "sea")).is_err());
    }

    #[test]
    fn crc32_matches_the_png_reference() {
        // IEEE CRC-32 of "123456789" is 0xCBF43926.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
