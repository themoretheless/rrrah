//! Projects catalog state onto an asset's metadata.
//!
//! Editing tags in the catalog is not enough: the metadata next to the file has
//! to reflect the new year, place, albums and keywords as well. This module
//! reads the asset back from the `lin` catalog — so what is written is exactly
//! what the catalog now says — and embeds it in JPEG/PNG/WebP/TIFF/DNG or
//! writes a sidecar for containers without a safe metadata slot.
#![allow(clippy::cast_possible_truncation, clippy::missing_errors_doc)]

use std::path::PathBuf;

use crate::{
    catalog::Catalog,
    embed::{self, EmbedOutcome},
    error::CatalogError,
    tags::{ClearScope, TagPolicy},
    xmp::{self, SidecarOutcome},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataOutcome {
    Embedded(EmbedOutcome),
    Sidecar(SidecarOutcome),
}

/// Sidecar path that [`write_tags`] uses for an asset without a safe embedded
/// metadata slot.
pub fn sidecar_path(catalog: &Catalog, asset_id: i64) -> Result<PathBuf, CatalogError> {
    let (root, rel_path) = catalog.asset_location(asset_id)?;
    Ok(xmp::sidecar_for(&root.join(rel_path)))
}

/// Rewrites the asset's metadata from its current catalog tags: embedded in
/// JPEG/PNG/WebP/TIFF/DNG, sidecar for everything else.
pub fn write_tags(
    catalog: &Catalog,
    asset_id: i64,
    policy: &TagPolicy,
    clear: ClearScope,
) -> Result<MetadataOutcome, CatalogError> {
    write_tags_with_removals(catalog, asset_id, policy, clear, &[], &[])
}

/// Like [`write_tags`], while explicitly stripping removed flat and
/// hierarchical tags from an existing embedded or sidecar XMP packet.
pub fn write_tags_with_removals(
    catalog: &Catalog,
    asset_id: i64,
    policy: &TagPolicy,
    clear: ClearScope,
    removed_flat: &[String],
    removed_hierarchical: &[String],
) -> Result<MetadataOutcome, CatalogError> {
    let (root, rel_path) = catalog.asset_location(asset_id)?;
    let asset = root.join(rel_path);
    let mut tags = catalog.tag_snapshot(asset_id)?.tag_set(policy);
    tags.clear = clear;
    tags.removed_flat_keywords = removed_flat.to_vec();
    tags.removed_hierarchical = removed_hierarchical.to_vec();
    match embed::embed(&asset, &tags)? {
        EmbedOutcome::Unsupported => {
            let path = xmp::sidecar_for(&asset);
            Ok(MetadataOutcome::Sidecar(xmp::write_sidecar(&path, &tags)?))
        }
        outcome => Ok(MetadataOutcome::Embedded(outcome)),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Cursor,
        path::{Path, PathBuf},
    };

    use image::{ExtendedColorType, ImageEncoder};

    use super::*;
    use crate::{
        catalog::{Catalog, RootKind},
        date::CaptureTime,
        ingest::{AlbumDraft, AssetDraft, MediaFlags, PersonDraft, PlaceTags},
    };

    fn draft(rel_path: &str) -> AssetDraft {
        AssetDraft {
            uuid: "A1".into(),
            rel_path: PathBuf::from(rel_path),
            original_filename: "IMG_0001.JPG".into(),
            content_hash: None,
            bytes: Some(4),
            format: Some("jpeg".into()),
            width: None,
            height: None,
            capture: CaptureTime::parse("2020-03-05T10:00:00+04:00", None),
            gps: Some((41.69, 44.80)),
            place: PlaceTags {
                name: Some("Tbilisi".into()),
                city: Some("Tbilisi".into()),
                state: None,
                country: Some("Georgia".into()),
                country_code: Some("GE".into()),
            },
            favorite: false,
            hidden: false,
            rating: None,
            media: MediaFlags::default(),
            uti: None,
            date_added: None,
            date_modified: None,
            albums: vec![AlbumDraft {
                uuid: None,
                title: "Old album".into(),
                folder_path: String::new(),
            }],
            keywords: vec!["apple-keyword".into()],
            persons: vec![PersonDraft {
                uuid: None,
                name: "Ana".into(),
            }],
            sidecar_path: None,
        }
    }

    fn real_jpeg() -> Vec<u8> {
        let image: image::ImageBuffer<image::Rgb<u8>, Vec<u8>> =
            image::ImageBuffer::from_fn(24, 16, |x, y| image::Rgb([(x * 9) as u8, (y * 13) as u8, 90]));
        let mut cursor = Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, 80)
            .write_image(image.as_raw(), 24, 16, ExtendedColorType::Rgb8)
            .unwrap();
        cursor.into_inner()
    }

    fn prepared(directory: &Path, file_bytes: &[u8]) -> (Catalog, i64) {
        let library = directory.join("library");
        let photo = library.join("2020/2020-03-05/A1_IMG_0001.JPG");
        fs::create_dir_all(photo.parent().unwrap()).unwrap();
        fs::write(&photo, file_bytes).unwrap();
        let mut catalog = Catalog::open(directory.join("catalog.sqlite")).unwrap();
        let root = catalog.root(&library, RootKind::AppleExport).unwrap();
        catalog
            .apply(root, &[draft("2020/2020-03-05/A1_IMG_0001.JPG")])
            .unwrap();
        let id = catalog.asset_id_by_uuid("A1").unwrap().unwrap();
        (catalog, id)
    }

    fn sidecar(catalog: &Catalog, id: i64) -> PathBuf {
        sidecar_path(catalog, id).unwrap()
    }

    #[test]
    fn unsupported_containers_get_a_sidecar_with_current_state() {
        let directory = tempfile::tempdir().unwrap();
        let (catalog, id) = prepared(directory.path(), b"jpeg");
        let outcome = write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        assert!(matches!(
            outcome,
            MetadataOutcome::Sidecar(SidecarOutcome::Written { .. })
        ));
        let path = sidecar(&catalog, id);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("<rdf:li>2020</rdf:li>"));
        assert!(text.contains("Old album"));
        assert!(text.contains("apple-keyword"));
        assert!(text.contains("Tbilisi"));
        assert!(text.contains("People|Ana"));
    }

    #[test]
    fn edits_reach_the_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        let (mut catalog, id) = prepared(directory.path(), b"jpeg");
        write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        catalog.set_year(id, Some(2022)).unwrap();
        catalog.set_city(id, Some("Batumi")).unwrap();
        catalog.add_album(id, "Trip", "Travel").unwrap();
        catalog.add_keyword(id, "user-keyword").unwrap();
        catalog.set_rating(id, Some(4)).unwrap();
        catalog.set_favorite(id, true).unwrap();
        let outcome = write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        assert!(matches!(
            outcome,
            MetadataOutcome::Sidecar(SidecarOutcome::Written { .. })
        ));
        let text = fs::read_to_string(sidecar(&catalog, id)).unwrap();
        assert!(text.contains("<rdf:li>2022</rdf:li>"), "{text}");
        assert!(text.contains("Batumi"));
        assert!(text.contains("Albums|Travel|Trip"));
        assert!(text.contains("user-keyword"));
        assert!(text.contains("<xmp:Rating>4</xmp:Rating>"));
        assert!(text.contains("2022-03-05T10:00:00+04:00"));
    }

    #[test]
    fn removing_album_and_keyword_updates_catalog_and_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        let (mut catalog, id) = prepared(directory.path(), b"jpeg");
        catalog.add_album(id, "Trip", "Travel").unwrap();
        catalog.add_keyword(id, "user-keyword").unwrap();
        write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();

        assert!(catalog.remove_album(id, "Trip", "Travel").unwrap());
        assert!(!catalog.remove_album(id, "Trip", "Travel").unwrap());
        assert!(catalog.remove_keyword(id, "user-keyword").unwrap());
        assert!(!catalog.remove_keyword(id, "user-keyword").unwrap());

        write_tags_with_removals(
            &catalog,
            id,
            &TagPolicy::default(),
            ClearScope::none(),
            &["Trip".to_owned(), "user-keyword".to_owned()],
            &[
                "Albums/Travel/Trip".to_owned(),
                "Keywords/user-keyword".to_owned(),
            ],
        )
        .unwrap();
        let text = fs::read_to_string(sidecar(&catalog, id)).unwrap();
        assert!(!text.contains("Trip"), "{text}");
        assert!(!text.contains("user-keyword"), "{text}");
        assert!(text.contains("Old album"), "unrelated album survives: {text}");
        assert!(
            text.contains("apple-keyword"),
            "unrelated keyword survives: {text}"
        );
    }

    #[test]
    fn reprojection_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let (catalog, id) = prepared(directory.path(), b"jpeg");
        write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        let outcome = write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        assert_eq!(outcome, MetadataOutcome::Sidecar(SidecarOutcome::Unchanged));
    }

    #[test]
    fn clearing_the_year_drops_the_date() {
        let directory = tempfile::tempdir().unwrap();
        let (mut catalog, id) = prepared(directory.path(), b"jpeg");
        write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        catalog.set_year(id, None).unwrap();
        write_tags(&catalog, id, &TagPolicy::default(), ClearScope::dates()).unwrap();
        let text = fs::read_to_string(sidecar(&catalog, id)).unwrap();
        assert!(!text.contains("2020-03-05T10:00:00+04:00"), "{text}");
        assert_eq!(catalog.tag_snapshot(id).unwrap().capture, None);
    }

    #[test]
    fn jpeg_metadata_is_embedded_and_stays_decodable() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = real_jpeg();
        let (mut catalog, id) = prepared(directory.path(), &bytes);
        let outcome = write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        assert!(
            matches!(outcome, MetadataOutcome::Embedded(EmbedOutcome::Embedded { .. })),
            "{outcome:?}"
        );
        assert!(
            !sidecar(&catalog, id).exists(),
            "embedded metadata needs no sidecar"
        );
        let (root, rel_path) = catalog.asset_location(id).unwrap();
        let asset = root.join(rel_path);
        let stored = fs::read(&asset).unwrap();
        assert!(
            stored
                .windows(b"http://ns.adobe.com/xap/1.0/".len())
                .any(|window| window == b"http://ns.adobe.com/xap/1.0/"),
            "JPEG must carry an XMP APP1 segment"
        );
        let decoded = image::load_from_memory_with_format(&stored, image::ImageFormat::Jpeg)
            .expect("jpeg still decodes");
        assert_eq!((decoded.width(), decoded.height()), (24, 16));

        catalog.set_year(id, Some(2024)).unwrap();
        catalog.add_keyword(id, "embedded-edit").unwrap();
        let outcome = write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        assert!(matches!(
            outcome,
            MetadataOutcome::Embedded(EmbedOutcome::Embedded { .. })
        ));
        let stored = fs::read(&asset).unwrap();
        assert!(
            stored
                .windows(b"embedded-edit".len())
                .any(|window| window == b"embedded-edit"),
            "edited keyword must reach the embedded packet"
        );
        assert!(
            stored
                .windows(b"Year|2024".len())
                .any(|window| window == b"Year|2024"),
            "edited year must reach the embedded packet"
        );
        let outcome = write_tags(&catalog, id, &TagPolicy::default(), ClearScope::none()).unwrap();
        assert_eq!(outcome, MetadataOutcome::Embedded(EmbedOutcome::Unchanged));
    }
}
