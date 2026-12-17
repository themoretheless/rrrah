use crate::{
    DecodeRequest,
    raster::{MAX_RASTER_BYTES, RasterDecodeError},
};
use image::ImageDecoder;
use resvg::{tiny_skia, usvg};
use rrrah_core::{DecodedRaster, RasterColorSpace, RasterPixels};
use std::{
    io::Cursor,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
struct FontSnapshot {
    database: Arc<usvg::fontdb::Database>,
    identity: [u8; 32],
}
static FONTS: OnceLock<Result<FontSnapshot, String>> = OnceLock::new();

fn fonts() -> Result<&'static FontSnapshot, RasterDecodeError> {
    FONTS
        .get_or_init(|| {
            let mut database = usvg::fontdb::Database::new();
            database.load_system_fonts();
            snapshot_fonts(database, |path| std::fs::read(path))
        })
        .as_ref()
        .map_err(|e| RasterDecodeError::InvalidSvg(e.clone()))
}

fn snapshot_fonts(
    mut database: usvg::fontdb::Database,
    mut read_file: impl FnMut(&std::path::Path) -> std::io::Result<Vec<u8>>,
) -> Result<FontSnapshot, String> {
    use std::collections::{BTreeMap, btree_map::Entry};
    use usvg::fontdb::Source;

    let faces: Vec<_> = database.faces().cloned().collect();
    let mut hash = blake3::Hasher::new();
    hash.update(b"rrrah-svg-font-snapshot-v1");
    for family in [
        usvg::fontdb::Family::Serif,
        usvg::fontdb::Family::SansSerif,
        usvg::fontdb::Family::Cursive,
        usvg::fontdb::Family::Fantasy,
        usvg::fontdb::Family::Monospace,
    ] {
        let name = database.family_name(&family);
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
    }
    // A collection exposes multiple faces backed by the same file. Read it
    // once for this snapshot, but keep every face in the identity transcript.
    let mut files = BTreeMap::<_, ([u8; 32], Arc<Vec<u8>>)>::new();
    let mut retained = BTreeMap::new();
    let mut intern = |bytes: Vec<u8>| {
        let digest = *blake3::hash(&bytes).as_bytes();
        let data = retained.entry(digest).or_insert_with(|| Arc::new(bytes));
        (digest, Arc::clone(data))
    };
    let unavailable = || "loaded font data became unavailable".to_owned();
    for mut face in faces {
        let (digest, data) = match face.source {
            Source::File(path) => match files.entry(path) {
                Entry::Occupied(entry) => entry.get().clone(),
                Entry::Vacant(entry) => {
                    let bytes = read_file(entry.key()).map_err(|_| unavailable())?;
                    entry.insert(intern(bytes)).clone()
                }
            },
            _ => intern(
                database
                    .with_face_data(face.id, |bytes, _| bytes.to_vec())
                    .ok_or_else(unavailable)?,
            ),
        };
        hash.update(&digest);
        hash.update(&face.index.to_le_bytes());
        let metadata = format!(
            "{:?}|{}|{:?}|{:?}|{:?}|{}",
            face.families, face.post_script_name, face.style, face.weight, face.stretch, face.monospaced
        );
        hash.update(&(metadata.len() as u64).to_le_bytes());
        hash.update(metadata.as_bytes());
        database.remove_face(face.id);
        face.source = Source::Binary(data);
        database.push_face_info(face);
    }
    Ok(FontSnapshot {
        database: Arc::new(database),
        identity: *hash.finalize().as_bytes(),
    })
}

pub fn font_identity() -> Result<[u8; 32], RasterDecodeError> {
    Ok(fonts()?.identity)
}

// XML preflight and actual resolver requests have distinct byte budgets,
// but share the same color, allocation and decode checks.
fn validate_embedded_png(
    data: &[u8],
    request: &DecodeRequest,
    total: &AtomicU64,
) -> Result<(), RasterDecodeError> {
    let declaration = crate::png_color::declaration_for_request(data, request)?;
    if !matches!(
        declaration.color,
        Some(RasterColorSpace::Srgb | RasterColorSpace::AssumedSrgb)
    ) {
        return Err(RasterDecodeError::InvalidSvg(
            "embedded PNG color requires a transform".into(),
        ));
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(data), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_RASTER_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    let size = (u64::from(w) * u64::from(h)).saturating_mul(8);
    let previous = total.fetch_add(size, Ordering::Relaxed);
    if previous.saturating_add(size) > MAX_RASTER_BYTES {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    if decoder.icc_profile()?.is_some() {
        return Err(RasterDecodeError::InvalidSvg(
            "embedded ICC PNG requires color conversion".into(),
        ));
    }
    image::DynamicImage::from_decoder(decoder)?;
    request.check_cancelled()?;
    Ok(())
}

pub fn decode(bytes: &[u8], request: &DecodeRequest) -> Result<DecodedRaster, RasterDecodeError> {
    request.check_cancelled()?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| RasterDecodeError::InvalidSvg("non-UTF8 source".into()))?;
    let doc =
        usvg::roxmltree::Document::parse(text).map_err(|e| RasterDecodeError::InvalidSvg(e.to_string()))?;
    if doc.root_element().tag_name().name() != "svg" {
        return Err(RasterDecodeError::InvalidSvg("root is not svg".into()));
    }
    let mut has_text = false;
    let embedded_bytes = AtomicU64::new(0);
    for node in doc.descendants().filter(|n| n.is_element()) {
        let name = node.tag_name().name();
        has_text |= name == "text";
        if matches!(
            name,
            "foreignObject" | "script" | "animate" | "animateTransform" | "animateMotion" | "set"
        ) {
            return Err(RasterDecodeError::InvalidSvg(format!(
                "unsupported SVG element {}",
                node.tag_name().name()
            )));
        }
    }
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() == "use"
            && node
                .attributes()
                .any(|a| a.name() == "href" && !a.value().starts_with('#'))
        {
            return Err(RasterDecodeError::InvalidSvg(
                "external use reference unsupported".into(),
            ));
        }
        if !matches!(node.tag_name().name(), "image" | "feImage") {
            continue;
        }
        let hrefs: Vec<_> = node.attributes().filter(|a| a.name() == "href").collect();
        if hrefs.is_empty() {
            return Err(RasterDecodeError::InvalidSvg("image missing href".into()));
        }
        for attr in hrefs {
            if let Some(ns) = attr.namespace()
                && ns != "http://www.w3.org/1999/xlink"
                && ns != "http://www.w3.org/2000/svg"
            {
                return Err(RasterDecodeError::InvalidSvg(
                    "unsupported namespace on href attribute".into(),
                ));
            }
            let href = attr.value();
            if node.tag_name().name() == "feImage" && href.starts_with('#') {
                continue;
            }
            if !href.starts_with("data:image/png;") {
                return Err(RasterDecodeError::InvalidSvg(
                    "only embedded PNG images are supported".into(),
                ));
            }
            let url =
                data_url::DataUrl::process(href).map_err(|e| RasterDecodeError::InvalidSvg(e.to_string()))?;
            let (data, _) = url
                .decode_to_vec()
                .map_err(|e| RasterDecodeError::InvalidSvg(e.to_string()))?;
            validate_embedded_png(&data, request, &embedded_bytes)?;
        }
    }
    let resolver_error: std::sync::Mutex<Option<RasterDecodeError>> = std::sync::Mutex::new(None);
    let resolver_bytes = AtomicU64::new(0);
    let resolver_request = request.clone();
    let mut options = usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let error_slot = std::sync::Arc::new(resolver_error);
    let resolver_error_ref = std::sync::Arc::clone(&error_slot);
    options.image_href_resolver.resolve_data = Box::new(move |mime, data, _| {
        if mime != "image/png" {
            return None;
        }
        match validate_embedded_png(&data, &resolver_request, &resolver_bytes) {
            Ok(()) => Some(usvg::ImageKind::PNG(data)),
            Err(err) => {
                if let Ok(mut guard) = resolver_error_ref.lock()
                    && guard.is_none()
                {
                    *guard = Some(err);
                }
                None
            }
        }
    });
    if has_text {
        options.fontdb = fonts()?.database.clone();
    }
    // Reuse the exact document checked above, including its XML parsing policy.
    let tree =
        usvg::Tree::from_xmltree(&doc, &options).map_err(|e| RasterDecodeError::InvalidSvg(e.to_string()))?;
    drop(doc);
    if let Ok(mut guard) = error_slot.lock()
        && let Some(err) = guard.take()
    {
        return Err(err);
    }
    let size = tree.size().to_int_size();
    let width = size.width();
    let height = size.height();
    if u64::from(width) * u64::from(height) > MAX_RASTER_BYTES / 4 {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    let reservation = request
        .memory_budget
        .as_ref()
        .map(|budget| budget.try_reserve(u64::from(width) * u64::from(height) * 4))
        .transpose()
        .map_err(crate::DecodeError::Memory)?;
    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or(RasterDecodeError::OutputTooLarge)?;
    request.check_cancelled()?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    request.check_cancelled()?;
    // tiny-skia stores premultiplied sRGB bytes; the shared raster contract is straight alpha.
    let mut pixels = pixmap.take();
    for chunk in pixels.chunks_mut(16_384 * 4) {
        request.check_cancelled()?;
        for p in chunk.chunks_exact_mut(4) {
            match p[3] {
                255 => {}
                0 => p[..3].fill(0),
                alpha => {
                    let alpha = u32::from(alpha);
                    for c in &mut p[..3] {
                        *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
                    }
                }
            }
        }
    }
    let pixels = match reservation {
        Some(reservation) => reservation
            .try_adopt(pixels)
            .map_err(crate::DecodeError::Memory)?
            .into(),
        None => Arc::new(pixels).into(),
    };
    Ok(DecodedRaster::new(
        width,
        height,
        RasterPixels::Rgba8(pixels),
        RasterColorSpace::Srgb,
    )?)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_admission_precedes_pixmap_allocation_and_last_owner_retains_credit() {
        let source = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##;
        let refused = rrrah_core::MemoryBudget::new(399);
        let mut request = crate::DecodeRequest::new("bounded.svg");
        request.memory_budget = Some(refused.clone());
        assert!(super::decode(source, &request).is_err());
        assert_eq!((refused.used(), refused.peak()), (0, 0));
        let admitted = rrrah_core::MemoryBudget::new(400);
        request.memory_budget = Some(admitted.clone());
        let raster = super::decode(source, &request).unwrap();
        let rrrah_core::RasterPixels::Rgba8(pixels) = raster.pixels() else {
            panic!()
        };
        assert!(pixels.is_managed());
        assert!(pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
        let last = raster.clone();
        drop(raster);
        assert_eq!(admitted.used(), 400);
        drop(last);
        assert_eq!(admitted.used(), 0);
    }

    #[test]
    fn font_collections_freeze_once_per_path_and_preserve_face_identity() {
        use usvg::fontdb::{Database, FaceInfo, ID, Source};

        // Snapshotting runs after fontdb has enumerated the faces. Supply
        // that metadata directly so the test needs no installed fonts.
        let make_db = |second_index| {
            let mut db = Database::new();
            for (file, index) in [("a.ttc", 0), ("copy.ttc", 0), ("a.ttc", second_index)] {
                db.push_face_info(FaceInfo {
                    id: ID::dummy(),
                    source: Source::File(file.into()),
                    index,
                    families: Vec::new(),
                    post_script_name: "Fixture".into(),
                    style: Default::default(),
                    weight: Default::default(),
                    stretch: Default::default(),
                    monospaced: false,
                });
            }
            db
        };
        let mut reads = Vec::new();
        let snapshot = snapshot_fonts(make_db(1), |path| {
            reads.push(path.to_path_buf());
            Ok(vec![1, 2, 3])
        })
        .unwrap();
        assert_eq!(
            reads,
            [std::path::Path::new("a.ttc"), std::path::Path::new("copy.ttc")]
        );
        let faces: Vec<_> = snapshot.database.faces().collect();
        assert_eq!(faces.len(), 3);
        assert_eq!(faces[2].index, 1);
        let Source::Binary(first) = &faces[0].source else {
            panic!()
        };
        for face in &faces {
            let Source::Binary(data) = &face.source else {
                panic!()
            };
            assert!(Arc::ptr_eq(first, data));
        }
        let changed = snapshot_fonts(make_db(2), |_| Ok(vec![1, 2, 3])).unwrap();
        assert_ne!(snapshot.identity, changed.identity);
        let changed = snapshot_fonts(make_db(1), |_| Ok(vec![1, 2, 4])).unwrap();
        assert_ne!(snapshot.identity, changed.identity);
        assert!(snapshot_fonts(make_db(1), |_| Err(std::io::ErrorKind::NotFound.into())).is_err());
    }

    #[test]
    fn straight_alpha_across_chunk_boundary() {
        let source = br##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="65">
            <rect width="256" height="64" fill="#123456"/>
            <rect y="64" width="1" height="1" fill="#ff0000" fill-opacity="0.5"/>
        </svg>"##;
        let raster = decode(source, &DecodeRequest::new("boundary.svg")).unwrap();
        let RasterPixels::Rgba8(pixels) = raster.pixels() else {
            panic!()
        };
        let boundary = 16_384 * 4;
        assert_eq!(
            &pixels[boundary - 4..boundary + 8],
            &[18, 52, 86, 255, 255, 0, 0, 128, 0, 0, 0, 0]
        );
    }

    #[test]
    fn embedded_png_admission_and_rendering_use_the_same_limits() {
        // One opaque 1x1 RGBA8 pixel with an sRGB chunk.
        let url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAAXNSR0IArs4c6QAAAA1JREFUeJxjEJRP/g8AAmsBkxkIcIgAAAAASUVORK5CYII=";
        let request = DecodeRequest::new("embedded.svg");
        let (bytes, _) = data_url::DataUrl::process(url).unwrap().decode_to_vec().unwrap();
        let total = AtomicU64::new(MAX_RASTER_BYTES - 8);
        validate_embedded_png(&bytes, &request, &total).unwrap();
        assert!(matches!(
            validate_embedded_png(&bytes, &request, &total),
            Err(RasterDecodeError::OutputTooLarge)
        ));
        let source = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><image href="{url}" width="1" height="1"/></svg>"#
        );
        let output = decode(source.as_bytes(), &request).unwrap();
        let RasterPixels::Rgba8(pixels) = output.pixels() else {
            panic!()
        };
        assert_eq!(&pixels[..], &[17, 31, 99, 255]);
    }

    #[test]
    fn fill_and_straight_alpha() {
        let f=decode(br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="1"><rect width="1" height="1" fill="red" fill-opacity="0.5"/></svg>"#,&DecodeRequest::new("unused")).unwrap();
        let RasterPixels::Rgba8(p) = f.pixels() else {
            panic!()
        };
        assert_eq!(&p[..], [255, 0, 0, 128, 0, 0, 0, 0]);
    }
    #[test]
    fn unsupported_content_is_not_silently_dropped() {
        for element in ["image", "foreignObject", "animate"] {
            let text =
                format!("<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'><{element}/></svg>");
            assert!(decode(text.as_bytes(), &DecodeRequest::new("unused")).is_err());
        }
    }

    #[test]
    fn xml_preflight_keeps_the_dtd_restriction() {
        let source = br#"<!DOCTYPE svg [<!ENTITY side "4">]>
            <svg xmlns="http://www.w3.org/2000/svg" width="&side;" height="4"/>"#;
        assert!(matches!(
            decode(source, &DecodeRequest::new("entities.svg")),
            Err(RasterDecodeError::InvalidSvg(_))
        ));
    }

    #[test]
    fn oversized_viewport() {
        assert!(matches!(
            decode(
                b"<svg xmlns='http://www.w3.org/2000/svg' width='100000' height='100000'/>",
                &DecodeRequest::new("unused")
            ),
            Err(RasterDecodeError::OutputTooLarge)
        ));
    }
    #[test]
    fn feimage_and_namespaced_href_cannot_bypass_embedded_png_preflight() {
        let feimage_ext = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><defs><filter id="f"><feImage href="https://example.invalid/a.png"/></filter></defs><rect width="4" height="4" filter="url(#f)"/></svg>"#;
        assert!(decode(feimage_ext, &DecodeRequest::new("fe.svg")).is_err());

        let dual_href = br#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:x="urn:x" width="4" height="4"><image x:href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==" xlink:href="https://example.invalid/bypass.png" width="4" height="4"/></svg>"#;
        assert!(decode(dual_href, &DecodeRequest::new("dual.svg")).is_err());
    }
}
