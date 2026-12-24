//! Reader for the JSON that `osxphotos query --json` prints.
//!
//! The payload is a JSON array of `PhotoInfo.asdict(shallow=False)` objects.
//! Every field the importer uses was confirmed against osxphotos 0.78.3
//! sources (`osxphotos/photoinfo.py::_asdict_uncached`, `personinfo.py`,
//! `albuminfo.py`, `placeinfo.py`); keys that osxphotos does not emit are
//! never required here, so a newer payload that drops a field still parses.
#![allow(clippy::missing_errors_doc, clippy::struct_excessive_bools)]

use std::{collections::BTreeMap, fs::File, io::BufReader, path::Path};

use serde::Deserialize;

use crate::{
    date::{CaptureTime, parse_manifest_date},
    error::CatalogError,
    ingest::{AlbumDraft, MediaFlags, PersonDraft, PlaceTags},
};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AppleManifestPhoto {
    pub uuid: String,
    pub filename: Option<String>,
    pub original_filename: Option<String>,
    pub date: Option<String>,
    pub date_original: Option<String>,
    pub date_added: Option<String>,
    pub date_modified: Option<String>,
    pub tzoffset: Option<i64>,
    pub favorite: bool,
    pub hidden: bool,
    pub visible: bool,
    pub rating: Option<u8>,
    pub keywords: Vec<String>,
    pub persons: Vec<String>,
    pub albums: Vec<String>,
    pub folders: BTreeMap<String, Vec<String>>,
    pub album_info: Vec<AppleAlbumInfo>,
    pub person_info: Vec<ApplePersonInfo>,
    pub place: Option<ApplePlace>,
    pub location: Option<[f64; 2]>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub uti: Option<String>,
    pub original_filesize: Option<u64>,
    pub path: Option<String>,
    pub path_edited: Option<String>,
    pub path_live_photo: Option<String>,
    pub path_raw: Option<String>,
    pub has_raw: bool,
    pub raw_original: bool,
    pub isphoto: bool,
    pub ismovie: bool,
    pub live_photo: bool,
    pub hasadjustments: bool,
    pub ismissing: bool,
    pub incloud: Option<bool>,
    pub iscloudasset: Option<bool>,
    pub exif_info: Option<AppleExifInfo>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AppleAlbumInfo {
    pub uuid: Option<String>,
    pub title: Option<String>,
    pub folder_names: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ApplePersonInfo {
    pub uuid: Option<String>,
    pub name: Option<String>,
    pub displayname: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ApplePlace {
    pub name: Option<String>,
    pub names: Option<ApplePlaceNames>,
    pub country_code: Option<String>,
    pub address_str: Option<String>,
    pub address: Option<AppleAddress>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ApplePlaceNames {
    pub country: Vec<String>,
    pub state_province: Vec<String>,
    pub sub_administrative_area: Vec<String>,
    pub city: Vec<String>,
    pub postal_code: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AppleAddress {
    pub city: Option<String>,
    pub state: Option<String>,
    pub state_province: Option<String>,
    pub country: Option<String>,
    pub iso_country_code: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AppleExifInfo {
    pub date: Option<String>,
    pub tzoffset: Option<i64>,
}

/// Reads the whole manifest. Streaming `serde_json` keeps peak memory at one
/// parsed array while still validating the complete document.
pub fn parse_manifest(path: &Path) -> Result<Vec<AppleManifestPhoto>, CatalogError> {
    let file = File::open(path).map_err(|error| crate::error::io_error("open manifest", path, error))?;
    let reader = BufReader::new(file);
    serde_json::from_reader(reader).map_err(|source| CatalogError::ManifestJson {
        path: path.to_owned(),
        source,
    })
}

impl AppleManifestPhoto {
    /// Capture instant in the photo's own timezone. `date` is Apple's create
    /// date; `date_original` and `exif_info.date` are the fallbacks when an
    /// older library leaves it null.
    pub fn capture_time(&self, manifest: &Path) -> Result<Option<CaptureTime>, CatalogError> {
        let text = self
            .date
            .as_deref()
            .or(self.date_original.as_deref())
            .or_else(|| self.exif_info.as_ref().and_then(|info| info.date.as_deref()));
        let Some(text) = text else {
            return Ok(None);
        };
        let offset = self
            .tzoffset
            .or_else(|| self.exif_info.as_ref().and_then(|info| info.tzoffset));
        parse_manifest_date(manifest, &self.uuid, text, offset).map(Some)
    }

    /// Top-level `location` first, then the separate latitude/longitude pair.
    /// Exactly `(0.0, 0.0)` is treated as "no fix": Apple writes that pair for
    /// assets whose GPS was never resolved, and it would put every such photo
    /// on Null Island.
    pub fn gps(&self) -> Option<(f64, f64)> {
        if let Some([latitude, longitude]) = self.location
            && valid_coordinates(latitude, longitude)
        {
            return Some((latitude, longitude));
        }
        match (self.latitude, self.longitude) {
            (Some(latitude), Some(longitude)) if valid_coordinates(latitude, longitude) => {
                Some((latitude, longitude))
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn place_tags(&self) -> PlaceTags {
        let Some(place) = &self.place else {
            return PlaceTags::default();
        };
        let names = place.names.as_ref();
        let address = place.address.as_ref();
        PlaceTags {
            name: clean(place.name.as_deref()),
            city: clean(
                names
                    .and_then(|names| names.city.first().map(String::as_str))
                    .or_else(|| address.and_then(|address| address.city.as_deref())),
            ),
            state: clean(
                names
                    .and_then(|names| names.state_province.first().map(String::as_str))
                    .or_else(|| address.and_then(|address| address.state.as_deref()))
                    .or_else(|| address.and_then(|address| address.state_province.as_deref())),
            ),
            country: clean(
                names
                    .and_then(|names| names.country.first().map(String::as_str))
                    .or_else(|| address.and_then(|address| address.country.as_deref())),
            ),
            country_code: clean(
                place
                    .country_code
                    .as_deref()
                    .or_else(|| address.and_then(|address| address.iso_country_code.as_deref())),
            ),
        }
    }

    /// Albums with their folder path. `album_info` carries the folder chain;
    /// `albums` + `folders` is the fallback for payloads that only keep the
    /// shallow keys.
    #[must_use]
    pub fn album_entries(&self) -> Vec<AlbumDraft> {
        if !self.album_info.is_empty() {
            return self
                .album_info
                .iter()
                .filter_map(|album| {
                    let title = album.title.as_deref().map(str::trim).filter(|t| !t.is_empty())?;
                    Some(AlbumDraft {
                        uuid: album.uuid.clone(),
                        title: title.to_owned(),
                        folder_path: join_folders(&album.folder_names),
                    })
                })
                .collect();
        }
        self.albums
            .iter()
            .map(|title| AlbumDraft {
                uuid: None,
                title: title.trim().to_owned(),
                folder_path: self
                    .folders
                    .get(title)
                    .map(|folders| join_folders(folders))
                    .unwrap_or_default(),
            })
            .filter(|album| !album.title.is_empty())
            .collect()
    }

    #[must_use]
    pub fn people(&self) -> Vec<PersonDraft> {
        if !self.person_info.is_empty() {
            return self
                .person_info
                .iter()
                .filter_map(|person| {
                    let name = person
                        .name
                        .as_deref()
                        .or(person.displayname.as_deref())
                        .map(str::trim)
                        .filter(|name| !name.is_empty())?;
                    Some(PersonDraft {
                        uuid: person.uuid.clone(),
                        name: name.to_owned(),
                    })
                })
                .collect();
        }
        self.persons
            .iter()
            .map(|name| PersonDraft {
                uuid: None,
                name: name.trim().to_owned(),
            })
            .filter(|person| !person.name.is_empty())
            .collect()
    }

    #[must_use]
    pub fn keywords(&self) -> Vec<String> {
        self.keywords
            .iter()
            .map(|keyword| keyword.trim().to_owned())
            .filter(|keyword| !keyword.is_empty())
            .collect()
    }

    #[must_use]
    pub fn media_flags(&self) -> MediaFlags {
        MediaFlags {
            is_video: self.ismovie,
            is_live: self.live_photo,
            is_edited: self.hasadjustments,
            has_raw: self.has_raw || self.raw_original,
        }
    }

    /// Path of the original file inside the Photos library, when Photos has
    /// downloaded it. `path_edited` is deliberately not used as a fallback:
    /// the manager imports originals and keeps the edit in Apple's library.
    #[must_use]
    pub fn original_path(&self) -> Option<&Path> {
        self.path.as_deref().map(Path::new)
    }

    #[must_use]
    pub fn best_filename(&self) -> Option<&str> {
        self.original_filename
            .as_deref()
            .or(self.filename.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    /// True when the bytes are known to be missing from disk and must be
    /// fetched from iCloud by `osxphotos export --download-missing`.
    #[must_use]
    pub fn cloud_only(&self) -> bool {
        self.ismissing || self.incloud == Some(true)
    }
}

fn valid_coordinates(latitude: f64, longitude: f64) -> bool {
    latitude.is_finite()
        && longitude.is_finite()
        && (-90.0..=90.0).contains(&latitude)
        && (-180.0..=180.0).contains(&longitude)
        && !(latitude == 0.0 && longitude == 0.0)
}

fn clean(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn join_folders(folders: &[String]) -> String {
    folders
        .iter()
        .map(|folder| folder.trim())
        .filter(|folder| !folder.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(json: &str) -> AppleManifestPhoto {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn maps_place_and_location() {
        let photo = photo(
            r#"{
                "uuid": "A1",
                "date": "2023-05-17T09:30:00-04:00",
                "tzoffset": -14400,
                "location": [41.6938, 44.8015],
                "place": {
                    "name": "Tbilisi",
                    "country_code": "GE",
                    "names": {"city": ["Tbilisi"], "country": ["Georgia"], "state_province": []},
                    "address": {"city": "Tbilisi", "country": "Georgia", "iso_country_code": "GE"}
                }
            }"#,
        );
        assert_eq!(photo.gps(), Some((41.6938, 44.8015)));
        let place = photo.place_tags();
        assert_eq!(place.city.as_deref(), Some("Tbilisi"));
        assert_eq!(place.country.as_deref(), Some("Georgia"));
        assert_eq!(place.country_code.as_deref(), Some("GE"));
        let capture = photo.capture_time(Path::new("m.json")).unwrap().unwrap();
        assert_eq!(capture.local.iso(), "2023-05-17");
    }

    #[test]
    fn null_island_is_not_a_location() {
        let photo = photo(r#"{"uuid": "A1", "location": [0.0, 0.0]}"#);
        assert_eq!(photo.gps(), None);
    }

    #[test]
    fn albums_keep_folder_path() {
        let photo = photo(
            r#"{
                "uuid": "A1",
                "albums": ["Trip"],
                "album_info": [
                    {"uuid": "AL1", "title": "Trip", "folder_names": ["Travel", "2023"]}
                ]
            }"#,
        );
        let albums = photo.album_entries();
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].title, "Trip");
        assert_eq!(albums[0].folder_path, "Travel/2023");
        assert_eq!(albums[0].uuid.as_deref(), Some("AL1"));
    }

    #[test]
    fn albums_fall_back_to_shallow_keys() {
        let photo = photo(r#"{"uuid": "A1", "albums": ["Trip"], "folders": {"Trip": ["Travel"]}}"#);
        let albums = photo.album_entries();
        assert_eq!(albums[0].folder_path, "Travel");
    }

    #[test]
    fn cloud_only_detection() {
        assert!(photo(r#"{"uuid":"A1","ismissing":true}"#).cloud_only());
        assert!(photo(r#"{"uuid":"A1","incloud":true}"#).cloud_only());
        assert!(!photo(r#"{"uuid":"A1","incloud":false}"#).cloud_only());
        assert!(!photo(r#"{"uuid":"A1"}"#).cloud_only());
    }

    #[test]
    fn accepts_unknown_and_missing_keys() {
        let photo = photo(r#"{"uuid": "A1", "future_key": {"nested": [1,2,3]}}"#);
        assert_eq!(photo.uuid, "A1");
        assert!(photo.keywords().is_empty());
        assert_eq!(photo.gps(), None);
    }
}
