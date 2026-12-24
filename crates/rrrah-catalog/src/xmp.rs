//! XMP sidecar projection.
//!
//! One canonical `<rdf:Description>` is written per sidecar. Properties the
//! manager owns (date, GPS, place, rating, keywords, hierarchy) are removed
//! from every description first, then merged back from the catalog plus
//! whatever another tool had already added — a re-import never drops a
//! keyword somebody typed in Lightroom. Unknown namespaces and foreign
//! properties are left exactly as they are, byte for byte.
#![allow(
    clippy::cast_possible_truncation,
    clippy::format_push_string,
    clippy::missing_errors_doc
)]

use std::{fs, ops::Range, path::Path};

use crate::{
    error::{CatalogError, io_error},
    tags::{ClearScope, TagSet},
};

pub const NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
const NS_EXIF: &str = "http://ns.adobe.com/exif/1.0/";
const NS_PHOTOSHOP: &str = "http://ns.adobe.com/photoshop/1.0/";
const NS_IPTC_CORE: &str = "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/";
const NS_XMP: &str = "http://ns.adobe.com/xap/1.0/";
const NS_LR: &str = "http://ns.adobe.com/lightroom/1.0/";
const NS_DIGIKAM: &str = "http://www.digikam.org/ns/1.0/";

const MAX_SIDECAR_BYTES: u64 = 1 << 20;

/// `<name>.<ext>.xmp` next to `asset`; the convention rrrah, darktable and
/// digiKam use by default.
#[must_use]
pub fn sidecar_for(asset: &Path) -> std::path::PathBuf {
    let mut name = asset
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".xmp");
    asset.with_file_name(name)
}

/// (namespace, local name) of every property this module rewrites.
const OWNED: &[(&str, &str)] = &[
    (NS_DC, "subject"),
    (NS_LR, "hierarchicalSubject"),
    (NS_DIGIKAM, "TagsList"),
    (NS_EXIF, "DateTimeOriginal"),
    (NS_EXIF, "GPSLatitude"),
    (NS_EXIF, "GPSLongitude"),
    (NS_PHOTOSHOP, "DateCreated"),
    (NS_PHOTOSHOP, "City"),
    (NS_PHOTOSHOP, "State"),
    (NS_PHOTOSHOP, "Country"),
    (NS_IPTC_CORE, "CountryCode"),
    (NS_IPTC_CORE, "Location"),
    (NS_XMP, "Rating"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidecarOutcome {
    Written { bytes: u64 },
    Unchanged,
}

/// The string form of every owned property, either read from an existing
/// sidecar or computed from a [`TagSet`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Values {
    date_original: Option<String>,
    date_created: Option<String>,
    gps_latitude: Option<String>,
    gps_longitude: Option<String>,
    location: Option<String>,
    city: Option<String>,
    state: Option<String>,
    country: Option<String>,
    country_code: Option<String>,
    rating: Option<String>,
    subject: Vec<String>,
    hierarchical: Vec<String>,
}

impl Values {
    fn from_tags(tags: &TagSet) -> Self {
        let (gps_latitude, gps_longitude) = match tags.gps {
            Some((latitude, longitude))
                if latitude.is_finite()
                    && (-90.0..=90.0).contains(&latitude)
                    && longitude.is_finite()
                    && (-180.0..=180.0).contains(&longitude) =>
            {
                (
                    Some(gps_text(latitude, 'N', 'S')),
                    Some(gps_text(longitude, 'E', 'W')),
                )
            }
            _ => (None, None),
        };
        Self {
            date_original: tags.date_original.clone(),
            date_created: tags.date_created.clone(),
            gps_latitude,
            gps_longitude,
            location: tags.location.clone(),
            city: tags.city.clone(),
            state: tags.state.clone(),
            country: tags.country.clone(),
            country_code: tags.country_code.clone(),
            rating: tags.rating.map(|rating| rating.to_string()),
            subject: tags.flat_keywords.clone(),
            hierarchical: tags.hierarchical.clone(),
        }
    }

    /// Catalog scalars win; a scalar the catalog does not know is preserved.
    /// Keyword lists are unioned so foreign tools keep their additions.
    /// Merge policy: the catalog wins where it has a value, a value only the
    /// file has is preserved, and an explicitly cleared field (`clear`) is
    /// dropped instead of resurrected from the existing packet.
    fn merge(
        tags: &Self,
        existing: &Self,
        clear: ClearScope,
        removed_flat: &[String],
        removed_hierarchical: &[String],
    ) -> Self {
        let kept_subject: Vec<String> = existing
            .subject
            .iter()
            .filter(|value| !removed_flat.iter().any(|r| r.eq_ignore_ascii_case(value)))
            .cloned()
            .collect();
        let kept_hierarchical: Vec<String> = existing
            .hierarchical
            .iter()
            .filter(|value| {
                !removed_hierarchical
                    .iter()
                    .any(|r| r.replace('|', "/").eq_ignore_ascii_case(value))
            })
            .cloned()
            .collect();
        Self {
            date_original: if clear.dates {
                None
            } else {
                tags.date_original
                    .clone()
                    .or_else(|| existing.date_original.clone())
            },
            date_created: if clear.dates {
                None
            } else {
                tags.date_created
                    .clone()
                    .or_else(|| existing.date_created.clone())
            },
            gps_latitude: tags
                .gps_latitude
                .clone()
                .or_else(|| existing.gps_latitude.clone()),
            gps_longitude: tags
                .gps_longitude
                .clone()
                .or_else(|| existing.gps_longitude.clone()),
            location: if clear.city {
                None
            } else {
                tags.location.clone().or_else(|| existing.location.clone())
            },
            city: if clear.city {
                None
            } else {
                tags.city.clone().or_else(|| existing.city.clone())
            },
            state: tags.state.clone().or_else(|| existing.state.clone()),
            country: tags.country.clone().or_else(|| existing.country.clone()),
            country_code: tags
                .country_code
                .clone()
                .or_else(|| existing.country_code.clone()),
            rating: if clear.rating {
                None
            } else {
                tags.rating.clone().or_else(|| existing.rating.clone())
            },
            subject: union(&tags.subject, &kept_subject),
            hierarchical: union(&tags.hierarchical, &kept_hierarchical),
        }
    }

    fn same_content(&self, other: &Self) -> bool {
        let scalars = self.date_original == other.date_original
            && self.date_created == other.date_created
            && self.gps_latitude == other.gps_latitude
            && self.gps_longitude == other.gps_longitude
            && self.location == other.location
            && self.city == other.city
            && self.state == other.state
            && self.country == other.country
            && self.country_code == other.country_code
            && self.rating == other.rating;
        scalars
            && as_set(&self.subject) == as_set(&other.subject)
            && as_set(&self.hierarchical) == as_set(&other.hierarchical)
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

fn union(a: &[String], b: &[String]) -> Vec<String> {
    let mut out = a.to_vec();
    for value in b {
        if !out.iter().any(|existing| existing == value) {
            out.push(value.clone());
        }
    }
    out
}

fn as_set(values: &[String]) -> Vec<&String> {
    let mut set: Vec<&String> = values.iter().collect();
    set.sort();
    set.dedup();
    set
}

/// Writes the merged projection next to `path`, atomically. Returns
/// [`SidecarOutcome::Unchanged`] when the file already carries exactly these
/// values, so repeated imports do not churn modification times.
pub fn write_sidecar(path: &Path, tags: &TagSet) -> Result<SidecarOutcome, CatalogError> {
    let existing_text = read_sidecar_text(path)?;
    let (existing_values, ranges) = match &existing_text {
        Some(text) => {
            let (values, ranges) = parse_owned(text).map_err(|message| CatalogError::Xmp {
                path: path.to_owned(),
                message,
            })?;
            (values, ranges)
        }
        None => (Values::default(), Vec::new()),
    };
    let desired = Values::merge(
        &Values::from_tags(tags),
        &existing_values,
        tags.clear,
        &tags.removed_flat_keywords,
        &tags.removed_hierarchical,
    );
    if existing_text.is_some() && existing_values.same_content(&desired) {
        return Ok(SidecarOutcome::Unchanged);
    }
    let document = match &existing_text {
        Some(text) => {
            let stripped = splice_out(text, ranges);
            insert_description(&stripped, &desired)
        }
        None => Ok(template(&desired)),
    }
    .map_err(|message| CatalogError::Xmp {
        path: path.to_owned(),
        message,
    })?;
    crate::fsutil::write_atomic(path, document.as_bytes(), "tmp")?;
    Ok(SidecarOutcome::Written {
        bytes: u64::try_from(document.len()).unwrap_or(u64::MAX),
    })
}

fn read_sidecar_text(path: &Path) -> Result<Option<String>, CatalogError> {
    match fs::metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(CatalogError::Invalid(format!(
                    "sidecar {} is not a regular file",
                    path.display()
                )));
            }
            if metadata.len() > MAX_SIDECAR_BYTES {
                return Err(CatalogError::Invalid(format!(
                    "sidecar {} exceeds {MAX_SIDECAR_BYTES} bytes",
                    path.display()
                )));
            }
            let bytes = fs::read(path).map_err(|error| io_error("read sidecar", path, error))?;
            let text = String::from_utf8(bytes)
                .map_err(|_| CatalogError::Invalid(format!("sidecar {} is not UTF-8", path.display())))?;
            Ok(Some(text))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("inspect sidecar", path, error)),
    }
}

/// Returns the owned values and the byte ranges of the elements holding them.
fn parse_owned(text: &str) -> Result<(Values, Vec<Range<usize>>), String> {
    let document = roxmltree::Document::parse(text).map_err(|error| format!("not XML: {error}"))?;
    let rdf = document
        .descendants()
        .find(|node| node.has_tag_name((NS_RDF, "RDF")))
        .ok_or_else(|| "document has no rdf:RDF element".to_owned())?;
    for description in rdf
        .children()
        .filter(|node| node.has_tag_name((NS_RDF, "Description")))
    {
        for attribute in description.attributes() {
            if let Some(namespace) = attribute.namespace()
                && OWNED
                    .iter()
                    .any(|(owned_ns, owned_name)| *owned_ns == namespace && *owned_name == attribute.name())
            {
                return Err(format!(
                    "property {}:{} is stored as an attribute, which this writer does not rewrite",
                    attribute.name(),
                    namespace
                ));
            }
        }
    }
    let mut values = Values::default();
    let mut ranges = Vec::new();
    for node in rdf.descendants().filter(roxmltree::Node::is_element) {
        let tag = node.tag_name();
        let Some(namespace) = tag.namespace() else {
            continue;
        };
        if !OWNED
            .iter()
            .any(|(owned_ns, owned_name)| *owned_ns == namespace && *owned_name == tag.name())
        {
            continue;
        }
        ranges.push(node.range());
        match (namespace, tag.name()) {
            (NS_DC, "subject") => values.subject = bag_values(node),
            // Lightroom separates hierarchy levels with `|`, digiKam with `/`.
            // The catalog keeps one canonical `/` form and converts on output.
            (NS_LR, "hierarchicalSubject") => {
                values
                    .hierarchical
                    .extend(bag_values(node).into_iter().map(|path| path.replace('|', "/")));
            }
            (NS_DIGIKAM, "TagsList") => values.hierarchical.extend(bag_values(node)),
            (NS_EXIF, "DateTimeOriginal") => values.date_original = node_text(node),
            (NS_EXIF, "GPSLatitude") => values.gps_latitude = node_text(node),
            (NS_EXIF, "GPSLongitude") => values.gps_longitude = node_text(node),
            (NS_PHOTOSHOP, "DateCreated") => values.date_created = node_text(node),
            (NS_PHOTOSHOP, "City") => values.city = node_text(node),
            (NS_PHOTOSHOP, "State") => values.state = node_text(node),
            (NS_PHOTOSHOP, "Country") => values.country = node_text(node),
            (NS_IPTC_CORE, "CountryCode") => values.country_code = node_text(node),
            (NS_IPTC_CORE, "Location") => values.location = node_text(node),
            (NS_XMP, "Rating") => values.rating = node_text(node),
            _ => {}
        }
    }
    // Garbage-collect `<rdf:Description>` shells that become empty after
    // stripping owned properties so repeated rewrites do not accumulate husks.
    for description in rdf
        .children()
        .filter(|node| node.has_tag_name((NS_RDF, "Description")))
    {
        let has_foreign_attr = description
            .attributes()
            .any(|attr| !(attr.namespace() == Some(NS_RDF) && attr.name() == "about"));
        let has_foreign_child = description.children().any(|child| {
            if child.is_element() {
                !child.tag_name().namespace().is_some_and(|ns| {
                    OWNED.iter().any(|(owned_ns, owned_name)| {
                        *owned_ns == ns && *owned_name == child.tag_name().name()
                    })
                })
            } else if child.is_text() {
                child.text().is_some_and(|t| !t.trim().is_empty())
            } else {
                false
            }
        });
        if !has_foreign_attr && !has_foreign_child {
            let desc_range = description.range();
            ranges.retain(|r| r.start < desc_range.start || r.end > desc_range.end);
            ranges.push(desc_range);
        }
    }
    Ok((values, ranges))
}

fn node_text(node: roxmltree::Node<'_, '_>) -> Option<String> {
    let text = node.text()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn bag_values(node: roxmltree::Node<'_, '_>) -> Vec<String> {
    let mut values: Vec<String> = node
        .descendants()
        .filter(|child| child.is_element() && child.tag_name().name() == "li")
        .filter_map(|child| child.text())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect();
    values.dedup();
    values
}

fn splice_out(text: &str, ranges: Vec<Range<usize>>) -> String {
    let mut sorted = ranges;
    sorted.sort_by_key(|range| range.start);
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for range in sorted {
        if range.start < cursor || range.end > text.len() {
            continue;
        }
        output.push_str(&text[cursor..range.start]);
        cursor = range.end;
    }
    output.push_str(&text[cursor..]);
    output
}

fn insert_description(text: &str, values: &Values) -> Result<String, String> {
    let document = roxmltree::Document::parse(text).map_err(|error| format!("not XML: {error}"))?;
    let rdf = document
        .descendants()
        .find(|node| node.has_tag_name((NS_RDF, "RDF")))
        .ok_or_else(|| "document has no rdf:RDF element".to_owned())?;
    let prefix = rdf.lookup_prefix(NS_RDF).unwrap_or("rdf");
    let closing = if prefix.is_empty() {
        "</RDF>".to_owned()
    } else {
        format!("</{prefix}:RDF>")
    };
    let range = rdf.range();
    let mut output = text.to_owned();
    let fragment = description(values);
    let element = &text[range.clone()];
    if element.trim_end().ends_with("/>") {
        let slash = element
            .rfind("/>")
            .ok_or_else(|| "malformed rdf:RDF element".to_owned())?;
        let at = range.start + slash;
        output.replace_range(at..range.end, &format!(">{fragment}{closing}"));
    } else {
        let at = element
            .rfind(&closing)
            .ok_or_else(|| "rdf:RDF element has no closing tag".to_owned())?;
        output.insert_str(range.start + at, &fragment);
    }
    Ok(output)
}

fn description(values: &Values) -> String {
    let mut out = String::from("\n  <rdf:Description rdf:about=\"\"");
    for (name, uri) in [
        ("rdf", NS_RDF),
        ("dc", NS_DC),
        ("exif", NS_EXIF),
        ("photoshop", NS_PHOTOSHOP),
        ("Iptc4xmpCore", NS_IPTC_CORE),
        ("xmp", NS_XMP),
        ("lr", NS_LR),
        ("digiKam", NS_DIGIKAM),
    ] {
        out.push_str(&format!("\n    xmlns:{name}=\"{}\"", escape_attr(uri)));
    }
    out.push_str(">\n");
    bag(&mut out, "dc:subject", &values.subject);
    let lightroom: Vec<String> = values
        .hierarchical
        .iter()
        .map(|path| path.replace('/', "|"))
        .collect();
    bag(&mut out, "lr:hierarchicalSubject", &lightroom);
    sequence(&mut out, "digiKam:TagsList", &values.hierarchical);
    simple(&mut out, "exif:DateTimeOriginal", values.date_original.as_deref());
    simple(&mut out, "photoshop:DateCreated", values.date_created.as_deref());
    simple(&mut out, "exif:GPSLatitude", values.gps_latitude.as_deref());
    simple(&mut out, "exif:GPSLongitude", values.gps_longitude.as_deref());
    simple(&mut out, "Iptc4xmpCore:Location", values.location.as_deref());
    simple(&mut out, "photoshop:City", values.city.as_deref());
    simple(&mut out, "photoshop:State", values.state.as_deref());
    simple(&mut out, "photoshop:Country", values.country.as_deref());
    simple(
        &mut out,
        "Iptc4xmpCore:CountryCode",
        values.country_code.as_deref(),
    );
    simple(&mut out, "xmp:Rating", values.rating.as_deref());
    out.push_str("  </rdf:Description>\n");
    out
}

fn bag(out: &mut String, name: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    out.push_str(&format!("    <{name}>\n      <rdf:Bag>\n"));
    for value in values {
        out.push_str(&format!("        <rdf:li>{}</rdf:li>\n", escape_text(value)));
    }
    out.push_str(&format!("      </rdf:Bag>\n    </{name}>\n"));
}

fn sequence(out: &mut String, name: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    out.push_str(&format!("    <{name}>\n      <rdf:Seq>\n"));
    for value in values {
        out.push_str(&format!("        <rdf:li>{}</rdf:li>\n", escape_text(value)));
    }
    out.push_str(&format!("      </rdf:Seq>\n    </{name}>\n"));
}

fn simple(out: &mut String, name: &str, value: Option<&str>) {
    let Some(value) = value else {
        return;
    };
    out.push_str(&format!("    <{name}>{}</{name}>\n", escape_text(value)));
}

fn template(values: &Values) -> String {
    let mut out = String::from(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">",
    );
    out.push_str(&description(values));
    out.push_str(" </rdf:RDF>\n</x:xmpmeta>\n");
    out
}

fn escape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            other => out.push(other),
        }
    }
    out
}

fn escape_attr(value: &str) -> String {
    let mut out = escape_text(value);
    out = out.replace('"', "&quot;");
    out.replace('\'', "&apos;")
}

/// `41 deg 43' 12.34" N`, the form `ExifTool` reads and writes.
fn gps_text(value: f64, positive: char, negative: char) -> String {
    let (hemisphere, magnitude) = if value < 0.0 {
        (negative, -value)
    } else {
        (positive, value)
    };
    let centiseconds = (magnitude * 360_000.0).round() as i64;
    let degrees = centiseconds / 360_000;
    let minutes = centiseconds % 360_000 / 6_000;
    let seconds = centiseconds % 6_000 / 100;
    let hundredths = centiseconds % 100;
    format!("{degrees} deg {minutes}' {seconds}.{hundredths:02}\" {hemisphere}")
}

/// Renders tags over an optional existing packet. Exposed for tests and for a
/// future "preview what would be written" flow.
pub fn render(tags: &TagSet, existing: Option<&str>) -> Result<String, String> {
    let (existing_values, ranges) = match existing {
        Some(text) => parse_owned(text)?,
        None => (Values::default(), Vec::new()),
    };
    let desired = Values::merge(
        &Values::from_tags(tags),
        &existing_values,
        tags.clear,
        &tags.removed_flat_keywords,
        &tags.removed_hierarchical,
    );
    if desired.is_empty() && existing.is_none() {
        return Ok(template(&desired));
    }
    match existing {
        Some(text) => insert_description(&splice_out(text, ranges), &desired),
        None => Ok(template(&desired)),
    }
}

/// True when an existing packet already carries exactly the values [`render`]
/// would produce from `tags`. Byte equality is not used: re-splicing a packet
/// can move whitespace, while the values stay identical.
pub fn packet_is_current(existing: &str, tags: &TagSet) -> Result<bool, String> {
    let (existing_values, _) = parse_owned(existing)?;
    let desired = Values::merge(
        &Values::from_tags(tags),
        &existing_values,
        tags.clear,
        &tags.removed_flat_keywords,
        &tags.removed_hierarchical,
    );
    Ok(existing_values.same_content(&desired))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> TagSet {
        TagSet {
            date_original: Some("2023-05-17T09:30:00-04:00".into()),
            date_created: Some("2023-05-17T09:30:00-04:00".into()),
            gps: Some((41.6938, 44.8015)),
            location: Some("Tbilisi".into()),
            city: Some("Tbilisi".into()),
            state: None,
            country: Some("Georgia".into()),
            country_code: Some("GE".into()),
            flat_keywords: vec!["2023".into(), "Trip".into()],
            hierarchical: vec!["Year/2023".into(), "Albums/Travel/Trip".into()],
            removed_flat_keywords: Vec::new(),
            removed_hierarchical: Vec::new(),
            rating: Some(4),
            clear: ClearScope::none(),
        }
    }

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn creates_packet_with_all_families() {
        let directory = tempdir();
        let path = directory.path().join("A1_IMG.HEIC.xmp");
        let outcome = write_sidecar(&path, &tags()).unwrap();
        assert!(matches!(outcome, SidecarOutcome::Written { .. }));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("<dc:subject>"));
        assert!(text.contains("<rdf:li>2023</rdf:li>"));
        assert!(text.contains("<lr:hierarchicalSubject>"));
        assert!(text.contains("<rdf:li>Year|2023</rdf:li>"));
        assert!(text.contains("<rdf:li>Albums|Travel|Trip</rdf:li>"));
        assert!(text.contains("<digiKam:TagsList>"));
        assert!(text.contains("<rdf:Seq>"));
        assert!(text.contains("<rdf:li>Albums/Travel/Trip</rdf:li>"));
        assert!(text.contains("<exif:GPSLatitude>41 deg 41' 37.68\" N</exif:GPSLatitude>"));
        assert!(text.contains("<exif:GPSLongitude>44 deg 48' 5.40\" E</exif:GPSLongitude>"));
        assert!(text.contains("<photoshop:City>Tbilisi</photoshop:City>"));
        assert!(text.contains("<xmp:Rating>4</xmp:Rating>"));
        assert!(text.contains("<Iptc4xmpCore:CountryCode>GE</Iptc4xmpCore:CountryCode>"));
    }

    #[test]
    fn second_write_is_unchanged() {
        let directory = tempdir();
        let path = directory.path().join("sidecar.xmp");
        write_sidecar(&path, &tags()).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        let outcome = write_sidecar(&path, &tags()).unwrap();
        assert_eq!(outcome, SidecarOutcome::Unchanged);
        assert_eq!(first, std::fs::read_to_string(&path).unwrap());
    }

    #[test]
    fn keeps_foreign_properties_and_keywords() {
        let directory = tempdir();
        let path = directory.path().join("sidecar.xmp");
        let existing = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:lr="http://ns.adobe.com/lightroom/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/">
   <dc:subject><rdf:Bag><rdf:li>hand-written</rdf:li></rdf:Bag></dc:subject>
   <lr:hierarchicalSubject><rdf:Bag><rdf:li>Places|France|Paris</rdf:li></rdf:Bag></lr:hierarchicalSubject>
   <crs:Exposure2012>+0.75</crs:Exposure2012>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
"#;
        std::fs::write(&path, existing).unwrap();
        write_sidecar(&path, &tags()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("crs:Exposure2012"));
        assert!(text.contains("hand-written"));
        // A Lightroom-style path survives a re-import in canonical form.
        assert!(text.contains("<rdf:li>Places/France/Paris</rdf:li>"));
        assert!(text.contains("<rdf:li>Places|France|Paris</rdf:li>"));
        assert_eq!(text.matches("<dc:subject>").count(), 1);
        assert_eq!(text.matches("<rdf:Description").count(), 2);
    }

    #[test]
    fn digikam_and_lightroom_hierarchy_stay_in_sync() {
        let directory = tempdir();
        let path = directory.path().join("sidecar.xmp");
        write_sidecar(&path, &tags()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let document = roxmltree::Document::parse(&text).unwrap();
        let collect = |name: &str, namespace: &str| -> Vec<String> {
            document
                .descendants()
                .find(|node| node.has_tag_name((namespace, name)))
                .map(|node| {
                    node.descendants()
                        .filter(|child| child.is_element() && child.tag_name().name() == "li")
                        .filter_map(|child| child.text())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(
            collect("hierarchicalSubject", NS_LR),
            vec!["Year|2023".to_owned(), "Albums|Travel|Trip".to_owned()]
        );
        assert_eq!(
            collect("TagsList", NS_DIGIKAM),
            vec!["Year/2023".to_owned(), "Albums/Travel/Trip".to_owned()]
        );
    }

    #[test]
    fn escapes_text_and_rejects_attribute_form() {
        assert_eq!(escape_text("a & b < c"), "a &amp; b &lt; c");
        let existing = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/" photoshop:City="Paris"/>
 </rdf:RDF>
</x:xmpmeta>
"#;
        let error = render(&tags(), Some(existing)).unwrap_err();
        assert!(error.contains("attribute"));
    }

    #[test]
    fn self_closing_rdf_is_expanded() {
        let existing = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"/>
</x:xmpmeta>
"#;
        let rendered = render(&tags(), Some(existing)).unwrap();
        assert!(rendered.contains("<rdf:Description"));
        assert!(!rendered.contains("/></rdf:RDF>"));
    }

    #[test]
    fn negative_coordinates_use_south_and_west() {
        let value = gps_text(-33.8688, 'N', 'S');
        assert!(value.ends_with('S'));
        let value = gps_text(-70.6483, 'E', 'W');
        assert!(value.ends_with('W'));
    }
}
