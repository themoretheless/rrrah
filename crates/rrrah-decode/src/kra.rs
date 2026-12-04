//! Krita saved composition. Native layers and animation remain separate contracts.
use crate::{
    DecodeRequest,
    raster::{MAX_RASTER_BYTES, RasterDecodeError, decode_raster_bytes},
};
use rrrah_core::DecodedRaster;
use std::io::Cursor;
fn bad(s: impl ToString) -> RasterDecodeError {
    RasterDecodeError::InvalidKra(s.to_string())
}
pub(crate) fn has_magic(bytes: &[u8]) -> bool {
    crate::ora::zip_mime_magic(bytes, b"application/x-krita")
        || crate::ora::zip_mime_magic(bytes, b"application/x-kra")
}
fn strip_safe_external_doctype(xml: &str) -> Result<std::borrow::Cow<'_, str>, RasterDecodeError> {
    if xml.contains("<!ENTITY") {
        return Err(bad("XML entity declarations are not allowed in Krita manifest"));
    }
    let Some(start) = xml.find("<!DOCTYPE") else {
        return Ok(std::borrow::Cow::Borrowed(xml));
    };
    let rest = &xml[start + "<!DOCTYPE".len()..];
    let mut in_quote: Option<u8> = None;
    let mut end_offset = None;
    for (idx, b) in rest.bytes().enumerate() {
        match (in_quote, b) {
            (Some(q), c) if c == q => in_quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => in_quote = Some(b),
            (None, b'[' | b'<') => {
                return Err(bad("internal DTD subset is not allowed in Krita manifest"));
            }
            (None, b'>') => {
                end_offset = Some(idx);
                break;
            }
            (None, _) => {}
        }
    }
    let end = start + "<!DOCTYPE".len() + end_offset.ok_or_else(|| bad("unterminated DOCTYPE"))? + 1;
    let mut sanitized = String::with_capacity(xml.len() - (end - start));
    sanitized.push_str(&xml[..start]);
    sanitized.push_str(&xml[end..]);
    if sanitized.contains("<!DOCTYPE") {
        return Err(bad("multiple DOCTYPE declarations"));
    }
    Ok(std::borrow::Cow::Owned(sanitized))
}

pub(crate) fn decode(bytes: &[u8], request: &DecodeRequest) -> Result<DecodedRaster, RasterDecodeError> {
    request.check_cancelled()?;
    let expected_count = crate::ora::preflight_zip_directory(bytes).map_err(bad)?;
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(bad)?;
    let names =
        crate::ora::inspect_unique_names(&mut archive, expected_count, request).map_err(|e| match e {
            RasterDecodeError::InvalidOra(s) => bad(s),
            other => other,
        })?;
    let mut read = |name, limit| {
        crate::ora::read_entry(&mut archive, name, limit, request).map_err(|e| match e {
            RasterDecodeError::InvalidOra(s) => bad(s),
            other => other,
        })
    };
    let mime = read("mimetype", 64)?;
    if mime.as_ref() != b"application/x-krita" && mime.as_ref() != b"application/x-kra" {
        return Err(bad("incorrect mimetype"));
    }
    let xml = read(
        if names.contains("maindoc.xml") {
            "maindoc.xml"
        } else {
            "root"
        },
        4 * 1024 * 1024,
    )?;
    let xml = std::str::from_utf8(&xml).map_err(bad)?;
    let xml = strip_safe_external_doctype(xml)?;
    let parse_opts = rrrah_vector::roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 100000,
        ..Default::default()
    };
    let doc = rrrah_vector::roxmltree::Document::parse_with_options(&xml, parse_opts).map_err(bad)?;
    let mut images = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "IMAGE");
    let image = images.next().ok_or_else(|| bad("missing IMAGE"))?;
    if images.next().is_some() {
        return Err(bad("multiple canvases"));
    }
    if image.attribute("mime") != Some("application/x-kra") {
        return Err(bad("incorrect document mime"));
    }
    let dimension = |name| {
        image
            .attribute(name)
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| *v > 0 && *v <= 65536)
            .ok_or_else(|| bad("invalid dimensions"))
    };
    let (width, height) = (dimension("width")?, dimension("height")?);
    if u64::from(width) * u64::from(height) > MAX_RASTER_BYTES / 8 {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    let merged = read("mergedimage.png", MAX_RASTER_BYTES)?;
    if !merged.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(bad("composition must be PNG"));
    }
    let frame = decode_raster_bytes(merged, request)?;
    if (frame.width(), frame.height()) != (width, height) {
        return Err(bad("composition canvas mismatch"));
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn fixture(mime: &str, width: u32, merged: bool) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("mimetype", options).unwrap();
        writer.write_all(mime.as_bytes()).unwrap();
        writer.start_file("root", options).unwrap();
        writer
            .write_all(
                format!("<DOC><IMAGE mime='application/x-kra' width='{width}' height='16'/></DOC>")
                    .as_bytes(),
            )
            .unwrap();
        if merged {
            writer.start_file("mergedimage.png", options).unwrap();
            writer
                .write_all(include_bytes!("../../../tests/fixtures/raster/pattern.png"))
                .unwrap();
        }
        writer.finish().unwrap().into_inner()
    }
    #[test]
    fn legacy_root_and_native_mime_are_read() {
        assert!(
            decode(
                &fixture("application/x-kra", 16, true),
                &DecodeRequest::new("x.kra")
            )
            .is_ok()
        );
    }
    #[test]
    fn invalid_identity_canvas_and_missing_merged_are_rejected() {
        for b in [
            fixture("image/openraster", 16, true),
            fixture("application/x-krita", 15, true),
            fixture("application/x-krita", 16, false),
        ] {
            assert!(matches!(
                decode(&b, &DecodeRequest::new("x.kra")),
                Err(RasterDecodeError::InvalidKra(_))
            ));
        }
    }
    #[test]
    fn rgb_icc_composition_reaches_display() {
        let f = decode(
            include_bytes!("../../../tests/fixtures/raster/pattern.profiled.png.kra"),
            &DecodeRequest::new("x.kra"),
        )
        .unwrap();
        assert!(matches!(f.color_space(), rrrah_core::RasterColorSpace::Icc(_)));
        assert!(crate::prepare_raster_for_display(&f).is_ok());
    }
    #[test]
    fn container_identity_overrides_raw_suffix() {
        let path = std::env::temp_dir().join(format!("rrrah-kra-magic-{}.cr3", std::process::id()));
        std::fs::write(
            &path,
            include_bytes!("../../../tests/fixtures/raster/pattern.png.kra"),
        )
        .unwrap();
        let result = crate::decode_image_file(&path);
        std::fs::remove_file(path).unwrap();
        assert!(matches!(result, Ok(crate::DecodedImage::Raster(_))));
    }
    #[test]
    fn internal_dtd_entity_expansion_is_rejected() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("mimetype", options).unwrap();
        writer.write_all(b"application/x-krita").unwrap();
        writer.start_file("maindoc.xml", options).unwrap();
        writer
            .write_all(
                b"<!DOCTYPE DOC [<!ENTITY a '1234567890'><!ENTITY b '&a;&a;&a;&a;'>]><DOC editor='&b;'><IMAGE mime='application/x-kra' width='16' height='16'/></DOC>",
            )
            .unwrap();
        writer.start_file("mergedimage.png", options).unwrap();
        writer
            .write_all(include_bytes!("../../../tests/fixtures/raster/pattern.png"))
            .unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        assert!(matches!(
            decode(&bytes, &DecodeRequest::new("bomb.kra")),
            Err(RasterDecodeError::InvalidKra(_))
        ));
    }
}
