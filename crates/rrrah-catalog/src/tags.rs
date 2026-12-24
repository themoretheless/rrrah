//! The tag vocabulary the manager projects onto files.
//!
//! Year, album and place are the three questions the library answers, so they
//! are also the three tag families written next to each file:
//!
//! * flat `dc:subject` keywords: `2023`, album titles, city — what a generic
//!   keyword browser (Immich, digiKam) shows;
//! * `lr:hierarchicalSubject`: `Year/2023`, `Albums/Travel/Trip`,
//!   `Places/Georgia/Tbilisi`, `People/Ana` — the structure Lightroom and
//!   darktable rebuild on import;
//! * scalar XMP fields: capture date, GPS, city/state/country, rating.
#![allow(clippy::struct_excessive_bools)]

use crate::{
    date::CaptureTime,
    ingest::{AlbumDraft, AssetDraft, PersonDraft, PlaceTags},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagPolicy {
    pub years: bool,
    pub albums: bool,
    pub places: bool,
    pub people: bool,
    pub apple_keywords: bool,
    pub favorite_as_rating: bool,
}

impl Default for TagPolicy {
    fn default() -> Self {
        Self {
            years: true,
            albums: true,
            places: true,
            people: true,
            apple_keywords: true,
            favorite_as_rating: false,
        }
    }
}

/// Fields the caller explicitly cleared, so the writer removes them instead of
/// keeping whatever another tool had written earlier. Imports leave every flag
/// off: an undated asset must not erase a date Lightroom added.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClearScope {
    pub dates: bool,
    pub city: bool,
    pub rating: bool,
}

impl ClearScope {
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn dates() -> Self {
        Self {
            dates: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn rating() -> Self {
        Self {
            rating: true,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagSet {
    pub date_original: Option<String>,
    pub date_created: Option<String>,
    pub gps: Option<(f64, f64)>,
    pub location: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
    pub flat_keywords: Vec<String>,
    pub hierarchical: Vec<String>,
    pub removed_flat_keywords: Vec<String>,
    pub removed_hierarchical: Vec<String>,
    pub rating: Option<u8>,
    pub clear: ClearScope,
}

impl TagSet {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.date_original.is_none()
            && self.gps.is_none()
            && self.city.is_none()
            && self.country.is_none()
            && self.flat_keywords.is_empty()
            && self.hierarchical.is_empty()
            && self.rating.is_none()
    }
}

/// Everything the tag projection needs, independent of where it came from:
/// an import draft or the catalog itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssetTags {
    pub capture: Option<CaptureTime>,
    pub gps: Option<(f64, f64)>,
    pub place: PlaceTags,
    pub albums: Vec<AlbumDraft>,
    pub keywords: Vec<String>,
    pub persons: Vec<PersonDraft>,
    pub favorite: bool,
    pub rating: Option<u8>,
}

impl AssetTags {
    #[must_use]
    pub fn tag_set(&self, policy: &TagPolicy) -> TagSet {
        build_from(self, policy)
    }
}

impl From<&AssetDraft> for AssetTags {
    fn from(draft: &AssetDraft) -> Self {
        Self {
            capture: draft.capture,
            gps: draft.gps,
            place: draft.place.clone(),
            albums: draft.albums.clone(),
            keywords: draft.keywords.clone(),
            persons: draft.persons.clone(),
            favorite: draft.favorite,
            rating: draft.rating,
        }
    }
}

#[must_use]
pub fn build(draft: &AssetDraft, policy: &TagPolicy) -> TagSet {
    build_from(&AssetTags::from(draft), policy)
}

#[must_use]
pub fn build_from(tags: &AssetTags, policy: &TagPolicy) -> TagSet {
    let mut flat = Vec::new();
    let mut hierarchical = Vec::new();

    let year = tags.capture.map(|capture| capture.local.year);
    if policy.years
        && let Some(year) = year
    {
        push_flat(&mut flat, &year.to_string());
        push_hierarchical(&mut hierarchical, &format!("Year/{year}"));
    }

    if policy.albums {
        for album in &tags.albums {
            push_flat(&mut flat, &album.title);
            let path = if album.folder_path.is_empty() {
                format!("Albums/{}", album.title)
            } else {
                format!("Albums/{}/{}", album.folder_path, album.title)
            };
            push_hierarchical(&mut hierarchical, &path);
        }
    }

    if policy.places {
        if let Some(city) = &tags.place.city {
            push_flat(&mut flat, city);
        } else if let Some(name) = &tags.place.name {
            push_flat(&mut flat, name);
        }
        let place_path = match (&tags.place.country, &tags.place.city) {
            (Some(country), Some(city)) => Some(format!("Places/{country}/{city}")),
            (Some(country), None) => Some(format!("Places/{country}")),
            (None, Some(city)) => Some(format!("Places/{city}")),
            (None, None) => None,
        };
        if let Some(path) = place_path {
            push_hierarchical(&mut hierarchical, &path);
        }
    }

    if policy.people {
        for person in &tags.persons {
            push_hierarchical(&mut hierarchical, &format!("People/{}", person.name));
        }
    }

    if policy.apple_keywords {
        for keyword in &tags.keywords {
            push_flat(&mut flat, keyword);
            push_hierarchical(&mut hierarchical, &format!("Keywords/{keyword}"));
        }
    }

    let rating = tags.rating.filter(|rating| (1..=5).contains(rating)).or({
        if policy.favorite_as_rating && tags.favorite {
            Some(5)
        } else {
            None
        }
    });

    TagSet {
        date_original: tags.capture.map(|capture| capture.local_iso()),
        date_created: tags.capture.map(|capture| capture.local_iso()),
        gps: tags.gps,
        location: tags.place.name.clone().or_else(|| tags.place.city.clone()),
        city: tags.place.city.clone(),
        state: tags.place.state.clone(),
        country: tags.place.country.clone(),
        country_code: tags.place.country_code.clone(),
        flat_keywords: flat,
        hierarchical,
        removed_flat_keywords: Vec::new(),
        removed_hierarchical: Vec::new(),
        rating,
        clear: ClearScope::none(),
    }
}

fn push_flat(list: &mut Vec<String>, value: &str) {
    push_unique(list, value.trim());
}

fn push_hierarchical(list: &mut Vec<String>, value: &str) {
    push_unique(list, value.trim());
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if value.is_empty() {
        return;
    }
    if list.iter().any(|existing| existing.eq_ignore_ascii_case(value)) {
        return;
    }
    list.push(value.to_owned());
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{
        date::CaptureTime,
        ingest::{AlbumDraft, MediaFlags, PersonDraft, PlaceTags},
    };

    fn draft() -> AssetDraft {
        AssetDraft {
            uuid: "A1".into(),
            rel_path: PathBuf::from("2023/2023-05-17/A1_IMG_0001.HEIC"),
            original_filename: "IMG_0001.HEIC".into(),
            content_hash: None,
            bytes: None,
            format: Some("heic".into()),
            width: None,
            height: None,
            capture: CaptureTime::parse("2023-05-17T09:30:00-04:00", None),
            gps: Some((41.6938, 44.8015)),
            place: PlaceTags {
                name: Some("Tbilisi".into()),
                city: Some("Tbilisi".into()),
                state: None,
                country: Some("Georgia".into()),
                country_code: Some("GE".into()),
            },
            favorite: true,
            hidden: false,
            rating: Some(3),
            media: MediaFlags::default(),
            uti: None,
            date_added: None,
            date_modified: None,
            albums: vec![AlbumDraft {
                uuid: Some("AL1".into()),
                title: "Trip".into(),
                folder_path: "Travel".into(),
            }],
            keywords: vec!["family".into()],
            persons: vec![PersonDraft {
                uuid: None,
                name: "Ana".into(),
            }],
            sidecar_path: None,
        }
    }

    #[test]
    fn builds_year_album_place_keywords() {
        let tags = build(&draft(), &TagPolicy::default());
        assert_eq!(tags.flat_keywords, vec!["2023", "Trip", "Tbilisi", "family"]);
        assert_eq!(
            tags.hierarchical,
            vec![
                "Year/2023",
                "Albums/Travel/Trip",
                "Places/Georgia/Tbilisi",
                "People/Ana",
                "Keywords/family"
            ]
        );
        assert_eq!(tags.rating, Some(3));
        assert_eq!(tags.date_original.as_deref(), Some("2023-05-17T09:30:00-04:00"));
    }

    #[test]
    fn policy_can_switch_families_off() {
        let policy = TagPolicy {
            years: false,
            albums: false,
            places: false,
            people: false,
            apple_keywords: false,
            favorite_as_rating: true,
        };
        let tags = build(&draft(), &policy);
        assert!(tags.flat_keywords.is_empty());
        assert!(tags.hierarchical.is_empty());
        assert_eq!(tags.rating, Some(3));
    }

    #[test]
    fn favorite_becomes_five_stars_only_when_asked() {
        let mut draft = draft();
        draft.rating = None;
        assert_eq!(build(&draft, &TagPolicy::default()).rating, None);
        let policy = TagPolicy {
            favorite_as_rating: true,
            ..TagPolicy::default()
        };
        assert_eq!(build(&draft, &policy).rating, Some(5));
    }

    #[test]
    fn undated_asset_has_no_year_tag() {
        let mut draft = draft();
        draft.capture = None;
        let tags = build(&draft, &TagPolicy::default());
        assert!(!tags.flat_keywords.iter().any(|value| value == "2023"));
        assert!(!tags.hierarchical.iter().any(|value| value.starts_with("Year/")));
    }
}
