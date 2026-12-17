//! Plain-text viewing: conservative detection, bounded decoding and one
//! paginated raster page per `image_index`.
//!
//! Text is not an image container, so detection happens only after every known
//! magic has failed and the `image` format guesser found nothing. Encoding is
//! explicit: UTF-8 (optionally with a BOM) or UTF-16 with a BOM. Legacy
//! single-byte encodings are refused instead of being guessed, because a wrong
//! guess silently changes the document. Pages are rendered through the existing
//! SVG text pipeline (system fonts) so the viewer keeps one raster path for
//! zoom, caching and pagination.

use crate::{
    DecodeError, DecodeRequest,
    raster::{MAX_RASTER_BYTES, RasterDecodeError},
};
use rrrah_core::DecodedRaster;
use std::borrow::Cow;

/// Largest text source admitted for viewing. Larger files keep a typed error
/// instead of being truncated or partially rendered.
pub(crate) const MAX_TEXT_BYTES: u64 = 32 * 1024 * 1024;
/// Lines drawn on one raster page.
const PAGE_LINES: usize = 64;
/// Display columns per page; longer lines wrap at display width.
const MAX_COLUMNS: usize = 120;
const FONT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 18.0;
const MARGIN: f32 = 16.0;
/// Advance of one narrow monospace cell at `FONT_SIZE`; East Asian glyphs take
/// two cells so their rendered width stays inside the page.
const CELL_ADVANCE: f32 = 8.6;
const TAB_WIDTH: usize = 4;
/// Allowed percentage of control characters, excluding tabs and line endings.
const MAX_CONTROL_SHARE_PERCENT: usize = 1;
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Extension candidates for plain-text discovery and page selection. Content
/// is validated separately; a binary file with one of these names is refused by
/// [`decode_if_text`] instead of being rendered.
pub(crate) const TEXT_EXTENSIONS: &[&str] = &[
    "txt",
    "text",
    "md",
    "markdown",
    "log",
    "csv",
    "tsv",
    "json",
    "jsonl",
    "ndjson",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "properties",
    "env",
    "xml",
    "html",
    "htm",
    "css",
    "scss",
    "js",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "jsx",
    "rs",
    "py",
    "rb",
    "go",
    "java",
    "kt",
    "kts",
    "c",
    "h",
    "cc",
    "cpp",
    "cxx",
    "hpp",
    "hh",
    "cs",
    "swift",
    "m",
    "mm",
    "sh",
    "bash",
    "zsh",
    "fish",
    "bat",
    "cmd",
    "ps1",
    "sql",
    "tex",
    "bib",
    "srt",
    "vtt",
    "diff",
    "patch",
    "cmake",
    "mk",
    "gradle",
    "gitignore",
    "gitattributes",
    "editorconfig",
];

pub(crate) fn has_text_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            TEXT_EXTENSIONS
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

/// Whether `path`/`bytes` should be rendered as a text page.
///
/// A file whose extension already names an image, RAW or vector container keeps
/// its typed decoder: text content in `photo.jpg`, a truncated `.xbm` or a
/// PostScript `.ai` must stay a decoder error instead of silently becoming a
/// text page. Text extensions and unknown/extension-less names are admitted by
/// content.
pub(crate) fn is_text_candidate(path: &std::path::Path, bytes: &[u8]) -> bool {
    has_text_extension(path) || probe_content(path, bytes).is_some()
}

fn probe_content<'a>(path: &std::path::Path, bytes: &'a [u8]) -> Option<Cow<'a, str>> {
    if crate::image_router::is_supported_container_path(path) {
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_text(bytes).ok();
    }
    if bytes.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    (printable_share(text) >= 100 - MAX_CONTROL_SHARE_PERCENT && text.chars().any(|c| !c.is_whitespace()))
        .then_some(Cow::Borrowed(text))
}

/// Named text must report encoding errors. Unrecognized content without a text
/// extension falls through to the remaining raster decoders.
pub(crate) fn decode_if_text(
    bytes: &[u8],
    request: &DecodeRequest,
) -> Result<Option<DecodedRaster>, RasterDecodeError> {
    let detected = if has_text_extension(&request.path) {
        None
    } else {
        let Some(text) = probe_content(&request.path, bytes) else {
            return Ok(None);
        };
        Some(text)
    };
    request.check_cancelled()?;
    let actual = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if actual > MAX_TEXT_BYTES {
        return Err(DecodeError::InputTooLarge {
            path: request.path.clone(),
            actual,
            limit: MAX_TEXT_BYTES,
        }
        .into());
    }
    // The UTF-8 probe counts the BOM as content. Validate the body alone
    // after stripping it, as for a named text file.
    let text = match detected {
        Some(text) if !bytes.starts_with(UTF8_BOM) => text,
        _ => decode_text(bytes)?,
    };
    let mut page = TextPage::new(request.image_index);
    normalized_lines(&text)
        .enumerate()
        .try_for_each(|(index, line)| {
            if index % 4096 == 0 {
                request.check_cancelled()?;
            }
            page.wrap_line(line);
            Ok::<_, DecodeError>(())
        })?;
    // Release decoded UTF-16 storage before the first page initializes fonts.
    drop(text);
    let page_count = page.total.div_ceil(PAGE_LINES).max(1);
    if request.image_index >= page_count {
        return Err(DecodeError::UnsupportedImageIndex {
            index: request.image_index,
        }
        .into());
    }
    let svg = page_svg(&page.lines);
    let raster = crate::svg::decode(svg.as_bytes(), request)?;
    Ok(Some(
        raster.with_image_selection(request.image_index, page_count)?,
    ))
}

fn decode_text(bytes: &[u8]) -> Result<Cow<'_, str>, RasterDecodeError> {
    let text = if let Some(body) = bytes.strip_prefix(UTF8_BOM) {
        Cow::Borrowed(std::str::from_utf8(body).map_err(|_| {
            RasterDecodeError::InvalidText("UTF-8 byte-order mark followed by invalid UTF-8".into())
        })?)
    } else if bytes.starts_with(&[0xFF, 0xFE]) && !bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        Cow::Owned(utf16_body(bytes, true).ok_or_else(|| {
            RasterDecodeError::InvalidText("invalid UTF-16LE text: odd length or unpaired surrogate".into())
        })?)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        Cow::Owned(utf16_body(bytes, false).ok_or_else(|| {
            RasterDecodeError::InvalidText("invalid UTF-16BE text: odd length or unpaired surrogate".into())
        })?)
    } else {
        Cow::Borrowed(std::str::from_utf8(bytes).map_err(|_| {
            RasterDecodeError::InvalidText(
                "not UTF-8 text; UTF-16 requires a byte-order mark and legacy single-byte encodings are refused"
                    .into(),
            )
        })?)
    };
    if printable_share(&text) < 100 - MAX_CONTROL_SHARE_PERCENT {
        return Err(RasterDecodeError::InvalidText(
            "control-character share exceeds the text threshold".into(),
        ));
    }
    Ok(text)
}

fn utf16_body(bytes: &[u8], little_endian: bool) -> Option<String> {
    let (pairs, extra) = bytes.get(2..)?.as_chunks::<2>();
    if !extra.is_empty() {
        return None;
    }
    let units = pairs.iter().map(|&pair| {
        if little_endian {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    });
    let mut text = String::with_capacity(pairs.len());
    for c in char::decode_utf16(units) {
        text.push(c.ok()?);
    }
    Some(text)
}

/// Split at CR first so only the LF immediately after each CR is consumed.
/// The final empty row is significant for page counts.
fn normalized_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\r').enumerate().flat_map(|(index, part)| {
        let part = if index == 0 {
            part
        } else {
            part.strip_prefix('\n').unwrap_or(part)
        };
        part.split('\n')
    })
}

/// Printable Unicode scalars as a whole percentage before line normalization.
fn printable_share(text: &str) -> usize {
    if text.is_empty() {
        return 100;
    }
    let (printable, total) = if text.is_ascii() {
        let controls = text
            .bytes()
            .filter(|b| b.is_ascii_control() && !matches!(b, b'\t' | b'\n' | b'\r'))
            .count();
        (text.len() - controls, text.len())
    } else {
        let mut printable = 0usize;
        let mut total = 0usize;
        for c in text.chars() {
            total += 1;
            if !c.is_control() || matches!(c, '\t' | '\n' | '\r') {
                printable += 1;
            }
        }
        (printable, total)
    };
    printable.saturating_mul(100).saturating_div(total)
}

/// Splits the document into pages while storing only the requested rows.
struct TextPage {
    index: usize,
    total: usize,
    lines: Vec<String>,
}

impl TextPage {
    fn new(index: usize) -> Self {
        Self {
            index,
            total: 0,
            lines: Vec::new(),
        }
    }

    fn selected(&self) -> bool {
        self.total / PAGE_LINES == self.index
    }

    fn finish_line(&mut self, current: &mut String) {
        if self.selected() {
            self.lines.push(std::mem::take(current));
        }
        self.total += 1;
    }

    /// Splits `line` into display-width segments of at most [`MAX_COLUMNS`] cells.
    /// Tabs expand to the next tab stop and control characters are shown as `·`;
    /// the decoded text itself is never modified.
    fn wrap_line(&mut self, line: &str) {
        if !self.selected() && guaranteed_single_row(line) {
            self.total += 1;
            return;
        }
        if line.len() > MAX_COLUMNS && line.is_ascii() && !line.as_bytes().contains(&b'\t') {
            // One byte per cell. Only turn the selected rows into display strings.
            for row in line.as_bytes().chunks(MAX_COLUMNS) {
                if self.selected() {
                    self.lines
                        .push(row.iter().map(|&byte| display_char(char::from(byte))).collect());
                }
                self.total += 1;
            }
            return;
        }
        self.wrap_cells(line);
    }

    fn wrap_cells(&mut self, line: &str) {
        let mut current = String::new();
        let mut column = 0usize;
        for c in line.chars() {
            if c == '\t' {
                let spaces = TAB_WIDTH - column % TAB_WIDTH;
                for _ in 0..spaces {
                    if column == MAX_COLUMNS {
                        self.finish_line(&mut current);
                        column = 0;
                    }
                    if self.selected() {
                        current.push(' ');
                    }
                    column += 1;
                }
                continue;
            }
            let c = display_char(c);
            let width = char_columns(c);
            if column + width > MAX_COLUMNS && column > 0 {
                self.finish_line(&mut current);
                column = 0;
            }
            if self.selected() {
                current.push(c);
            }
            column += width;
        }
        self.finish_line(&mut current);
    }
}

/// Every non-tab character occupies at most its UTF-8 byte length in
/// cells. Each tab adds at most TAB_WIDTH - 1 cells to that upper bound.
fn guaranteed_single_row(line: &str) -> bool {
    if line.len() > MAX_COLUMNS {
        return false;
    }
    let mut columns = line.len();
    if columns <= MAX_COLUMNS / TAB_WIDTH || !line.as_bytes().contains(&b'\t') {
        return true;
    }
    columns += (TAB_WIDTH - 1) * line.bytes().filter(|&b| b == b'\t').count();
    columns <= MAX_COLUMNS
}

fn display_char(c: char) -> char {
    if c.is_control() { '·' } else { c }
}

fn char_columns(c: char) -> usize {
    let code = c as u32;
    // Combining marks stay inside the previous cell.
    if matches!(
        code,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    ) {
        return 0;
    }
    // East Asian wide and fullwidth ranges occupy two cells.
    if matches!(
        code,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

fn page_svg(lines: &[String]) -> String {
    let width = (MARGIN * 2.0 + MAX_COLUMNS as f32 * CELL_ADVANCE).ceil();
    let height = (MARGIN * 2.0 + PAGE_LINES as f32 * LINE_HEIGHT).ceil();
    debug_assert!(
        u64::from(width as u32) * u64::from(height as u32) * 4 <= MAX_RASTER_BYTES,
        "text page must stay inside the raster byte limit"
    );
    let mut svg = String::with_capacity(128 + lines.len() * 96);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" \
         viewBox=\"0 0 {width} {height}\" xml:space=\"preserve\">"
    ));
    svg.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>"
    ));
    for (index, line) in lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let baseline = MARGIN + FONT_SIZE + index as f32 * LINE_HEIGHT;
        svg.push_str(&format!(
            "<text x=\"{MARGIN}\" y=\"{baseline}\" font-family=\"monospace\" \
             font-size=\"{FONT_SIZE}\" fill=\"#101010\">"
        ));
        for c in line.chars() {
            match c {
                '&' => svg.push_str("&amp;"),
                '<' => svg.push_str("&lt;"),
                '>' => svg.push_str("&gt;"),
                _ => svg.push(c),
            }
        }
        svg.push_str("</text>");
    }
    svg.push_str("</svg>");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    fn decode_page(bytes: &[u8], request: &DecodeRequest) -> Result<DecodedRaster, RasterDecodeError> {
        Ok(decode_if_text(bytes, request)?.expect("a text candidate"))
    }

    fn looks_like_text(bytes: &[u8]) -> bool {
        is_text_candidate(std::path::Path::new("README"), bytes)
    }

    fn page_width() -> u32 {
        (MARGIN * 2.0 + MAX_COLUMNS as f32 * CELL_ADVANCE).ceil() as u32
    }

    fn page_height() -> u32 {
        (MARGIN * 2.0 + PAGE_LINES as f32 * LINE_HEIGHT).ceil() as u32
    }

    #[test]
    fn utf8_utf16_and_bom_documents_share_one_page_pipeline() {
        for bytes in [
            b"plain ascii\nsecond line".as_slice(),
            b"\xEF\xBB\xBFutf-8 with bom".as_slice(),
            b"\xFF\xFEu\x00t\x00f\x001\x006\x00".as_slice(),
            b"\xFE\xFF\x00u\x00t\x00f\x001\x006".as_slice(),
        ] {
            assert!(looks_like_text(bytes), "{bytes:?} must be recognized as text");
            let raster = decode_page(bytes, &DecodeRequest::new("sample.txt")).unwrap();
            assert_eq!((raster.width(), raster.height()), (page_width(), page_height()));
            assert_eq!((raster.image_index(), raster.image_count()), (0, 1));
        }
        // UTF-8 BOM is stripped, not rendered as a zero-width character.
        let bom = decode_text(b"\xEF\xBB\xBFhi").unwrap();
        assert_eq!(bom, "hi");
        assert!(matches!(bom, Cow::Borrowed(_)));
        // CRLF and lone CR normalize to one line feed each.
        let decoded = decode_text(b"a\r\nb\rc").unwrap();
        assert!(matches!(decoded, Cow::Borrowed(_)));
        assert_eq!(normalized_lines(&decoded).collect::<Vec<_>>(), ["a", "b", "c"]);
    }

    #[test]
    fn text_extension_with_legacy_bytes_reports_a_text_error() {
        let path = std::env::temp_dir().join(format!(
            "rrrah-legacy-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&path, [0xCF_u8, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]).unwrap();
        let error = crate::decode_image(&DecodeRequest::new(&path)).unwrap_err();
        let _ = std::fs::remove_file(&path);
        assert!(matches!(error, RasterDecodeError::InvalidText(_)), "{error}");
    }

    #[test]
    fn container_extensions_keep_their_typed_decoders() {
        // Text content in a container-named file stays a decoder error instead of
        // silently turning into a text page.
        assert!(!is_text_candidate(
            std::path::Path::new("photo.jpg"),
            b"not an image"
        ));
        assert!(!is_text_candidate(
            std::path::Path::new("truncated.xbm"),
            b"#define x_width 8"
        ));
        assert!(!is_text_candidate(
            std::path::Path::new("page.ai"),
            b"%!PS-Adobe-3.0"
        ));
        // Text extensions and unknown or extension-less names are content-routed.
        assert!(is_text_candidate(std::path::Path::new("notes.txt"), b"hello"));
        assert!(is_text_candidate(std::path::Path::new("README"), b"hello"));
        // A text extension is authoritative even for binary content; the page
        // decode reports the precise text error instead of a container error.
        assert!(is_text_candidate(std::path::Path::new("notes.txt"), b"\0\0"));
        assert!(matches!(
            decode_page(b"\0\0", &DecodeRequest::new("notes.txt")),
            Err(RasterDecodeError::InvalidText(_))
        ));
    }

    #[test]
    fn content_routing_keeps_bom_thresholds_and_container_fallbacks() {
        let blank = decode_page(b"", &DecodeRequest::new("blank.txt")).unwrap();
        assert_eq!((blank.image_index(), blank.image_count()), (0, 1));
        let mut request = DecodeRequest::new("README");
        for bytes in [
            b"".as_slice(),
            b"text\0",
            b" \r\n",
            b"\xff\xfe\0\0",
            b"\xfe\xff\xd8\0",
        ] {
            assert!(decode_if_text(bytes, &request).unwrap().is_none());
        }
        assert!(
            decode_if_text(b"hello", &DecodeRequest::new("photo.jpg"))
                .unwrap()
                .is_none()
        );

        // The BOM makes the probe pass at exactly 99%. The page must still
        // reject the stripped body, whose one control is over the threshold.
        let bytes = format!("\u{feff}{}\u{1}", "x".repeat(98));
        assert!(is_text_candidate(&request.path, bytes.as_bytes()));
        assert!(matches!(
            decode_if_text(bytes.as_bytes(), &request),
            Err(RasterDecodeError::InvalidText(_))
        ));

        let source = "word\r\n".repeat(PAGE_LINES);
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(source.encode_utf16().flat_map(u16::to_le_bytes));
        request.image_index = 1;
        for bytes in [source.as_bytes(), &utf16] {
            let page = decode_if_text(bytes, &request).unwrap().unwrap();
            assert_eq!((page.image_index(), page.image_count()), (1, 2));
        }
    }

    #[test]
    fn size_limit_precedes_validation_only_for_declared_text() {
        let oversized = vec![0; MAX_TEXT_BYTES as usize + 1];
        assert!(matches!(
            decode_if_text(&oversized, &DecodeRequest::new("data.txt")),
            Err(RasterDecodeError::Source(DecodeError::InputTooLarge {
                limit: MAX_TEXT_BYTES,
                actual,
                ..
            })) if actual == MAX_TEXT_BYTES + 1
        ));
        assert!(
            decode_if_text(&oversized, &DecodeRequest::new("README"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn legacy_encodings_and_binary_payloads_are_refused() {
        // Windows-1251 "Привет": invalid UTF-8, so it is not guessed.
        let legacy = [0xCF_u8, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2];
        assert!(!looks_like_text(&legacy));
        let error = decode_page(&legacy, &DecodeRequest::new("legacy.txt")).unwrap_err();
        assert!(matches!(error, RasterDecodeError::InvalidText(_)));
        // NUL bytes are binary even when the rest parses as UTF-8.
        assert!(!looks_like_text(b"text\0with\0nul"));
        // Control-character share above the threshold is rejected too.
        let control_heavy = b"\x01".repeat(16);
        let mut bytes = control_heavy;
        bytes.extend_from_slice(b"text");
        assert!(!looks_like_text(&bytes));
        assert!(!looks_like_text(b""));
        // Odd-length UTF-16 is not text.
        assert!(!looks_like_text(&[0xFF, 0xFE, 0x41]));
    }

    #[test]
    fn pagination_is_bounded_and_out_of_range_indexes_are_typed() {
        let text = "line\n".repeat(PAGE_LINES * 2 + 1);
        let mut request = DecodeRequest::new("pages.txt");
        let first = decode_page(text.as_bytes(), &request).unwrap();
        assert_eq!((first.image_index(), first.image_count()), (0, 3));
        request.image_index = 2;
        let last = decode_page(text.as_bytes(), &request).unwrap();
        assert_eq!((last.image_index(), last.image_count()), (2, 3));
        request.image_index = 3;
        let error = decode_page(text.as_bytes(), &request).unwrap_err();
        assert!(matches!(
            error,
            RasterDecodeError::Source(DecodeError::UnsupportedImageIndex { index: 3 })
        ));
    }

    #[test]
    fn retains_only_requested_rows_across_wraps_and_blank_lines() {
        let mut page = TextPage::new(1);
        for _ in 1..PAGE_LINES {
            page.wrap_line("");
        }
        page.wrap_line(&format!("{}漢", "a".repeat(MAX_COLUMNS)));
        for _ in 1..PAGE_LINES {
            page.wrap_line("");
        }
        page.wrap_line("outside");
        assert_eq!(page.total, 2 * PAGE_LINES + 1);
        assert_eq!(page.lines.len(), PAGE_LINES);
        assert_eq!(page.lines[0], "漢");
        assert!(page.lines[1..].iter().all(String::is_empty));
        let mut missing = TextPage::new(usize::MAX);
        missing.wrap_line("outside");
        assert!(missing.lines.is_empty());
    }

    #[test]
    fn wrapping_expands_tabs_and_counts_wide_and_combining_glyphs() {
        let mut page = TextPage::new(0);
        page.wrap_line(&"a".repeat(MAX_COLUMNS + 1));
        let out = page.lines;
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].chars().count(), MAX_COLUMNS);
        assert_eq!(out[1], "a");

        // East Asian glyphs occupy two cells, so half as many fit on one line.
        let mut page = TextPage::new(0);
        page.wrap_line(&"漢".repeat(MAX_COLUMNS));
        let wide = page.lines;
        assert_eq!(wide[0].chars().count(), MAX_COLUMNS / 2);

        // A combining mark stays inside its base character's cell.
        let mut page = TextPage::new(0);
        page.wrap_line("e\u{0301}");
        let combining = page.lines;
        assert_eq!(combining, vec!["e\u{0301}".to_owned()]);

        let mut page = TextPage::new(0);
        page.wrap_line("a\tb");
        let tabs = page.lines;
        assert_eq!(tabs, vec!["a   b".to_owned()]);

        let mut page = TextPage::new(0);
        page.wrap_line("a\u{1}b");
        let controls = page.lines;
        assert_eq!(controls, vec!["a·b".to_owned()]);
    }

    #[test]
    fn row_shortcuts_match_full_cell_layout() {
        let lines = [
            String::new(),
            "\t".repeat(MAX_COLUMNS / TAB_WIDTH),
            "\t".repeat(MAX_COLUMNS / TAB_WIDTH + 1),
            "漢".repeat(MAX_COLUMNS / 2 + 1),
            "e\u{0301}".repeat(MAX_COLUMNS),
            format!("\t{}", "x".repeat(MAX_COLUMNS - TAB_WIDTH)),
            format!("\t{}\t", "x".repeat(MAX_COLUMNS - TAB_WIDTH)),
            "x".repeat(MAX_COLUMNS - 1) + "\tZ",
            "A".repeat(MAX_COLUMNS * PAGE_LINES) + "\u{1}B",
            "B".repeat(MAX_COLUMNS * 2),
            "c".repeat(MAX_COLUMNS) + "\t",
        ];
        for index in [0, 1, 2, usize::MAX] {
            let mut page = TextPage::new(index);
            let mut reference = TextPage::new(index);
            for line in &lines {
                page.wrap_line(line);
                reference.wrap_cells(line);
                assert_eq!(page.total, reference.total);
                assert_eq!(page.lines, reference.lines);
            }
        }
    }

    #[test]
    fn normalized_rows_preserve_empty_and_trailing_lines() {
        for source in [
            "",
            "\r",
            "\n",
            "\n\r",
            "\r\r\n",
            "\r\nabc\r",
            "a\rb\nc\r\nd\n\n",
            "a\r\n\n\r\r",
        ] {
            let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
            assert_eq!(
                normalized_lines(source).collect::<Vec<_>>(),
                normalized.split('\n').collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn control_threshold_uses_original_character_count() {
        for (printable, control) in [('a', '\u{7f}'), ('漢', '\u{80}'), ('©', '\u{9f}')] {
            let mut sample = printable.to_string().repeat(98);
            sample.push(control);
            assert!(matches!(
                decode_text(sample.as_bytes()),
                Err(RasterDecodeError::InvalidText(_))
            ));
            sample.push(printable);
            assert_eq!(decode_text(sample.as_bytes()).unwrap(), sample);
        }
    }

    #[test]
    fn utf16_surrogates_and_truncated_units_in_both_byte_orders() {
        let source = "x🌲\r\n漢";
        for (bom, encode) in [
            ([255, 254], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            ([254, 255], u16::to_be_bytes),
        ] {
            let mut bytes = bom.to_vec();
            bytes.extend(source.encode_utf16().flat_map(encode));
            assert_eq!(decode_text(&bytes).unwrap(), source);
            bytes.extend(encode(0xd800));
            assert!(matches!(
                decode_text(&bytes),
                Err(RasterDecodeError::InvalidText(_))
            ));
            bytes.pop();
            assert!(matches!(
                decode_text(&bytes),
                Err(RasterDecodeError::InvalidText(_))
            ));
        }
    }

    #[test]
    fn svg_page_escapes_markup_and_skips_blank_lines() {
        let svg = page_svg(&["<a & b>".into(), String::new(), "second".into()]);
        assert!(svg.starts_with(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\"",
            page_width(),
            page_height()
        )));
        assert!(svg.contains("&lt;a &amp; b&gt;"));
        assert_eq!(svg.matches("<text ").count(), 2);
        assert_eq!(svg.matches("fill=\"#ffffff\"").count(), 1);
    }

    #[test]
    fn cancellation_is_observed_before_decoding() {
        let generation = Arc::new(AtomicU64::new(1));
        let mut request = DecodeRequest::new("cancel.txt");
        request.cancellation = Some(crate::GenerationToken::new(generation.clone(), 1));
        generation.store(2, Ordering::Release);
        let error = decode_page(b"text", &request).unwrap_err();
        assert!(matches!(error, RasterDecodeError::Source(DecodeError::Cancelled)));
    }

    #[test]
    fn image_entrypoint_routes_a_text_file_to_the_text_page() {
        let path = std::env::temp_dir().join(format!(
            "rrrah-text-routing-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        // More than one page, so the file-level selection gate is exercised too.
        std::fs::write(&path, "line\n".repeat(PAGE_LINES * 2 + 1)).unwrap();
        let mut request = DecodeRequest::new(&path);
        let kind = crate::image_source_kind(&request).unwrap();
        assert!(matches!(kind, crate::ImageSourceKind::Raster));
        let decoded = crate::decode_image(&request).unwrap();
        let crate::DecodedImage::Raster(raster) = decoded else {
            panic!("text decodes through the raster path");
        };
        assert_eq!((raster.image_index(), raster.image_count()), (0, 3));
        assert_eq!((raster.width(), raster.height()), (page_width(), page_height()));
        // The second page is selectable through the same file entrypoint.
        request.image_index = 1;
        let decoded = crate::decode_image(&request).unwrap();
        let crate::DecodedImage::Raster(second) = decoded else {
            panic!("text pages remain raster pages");
        };
        assert_eq!((second.image_index(), second.image_count()), (1, 3));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[ignore = "requires a system monospace font through the SVG text pipeline"]
    fn rendered_page_contains_ink() {
        let raster = decode_page("Hello, text\n".as_bytes(), &DecodeRequest::new("ink.txt")).unwrap();
        let rrrah_core::RasterPixels::Rgba8(pixels) = raster.pixels() else {
            panic!("text pages are RGBA8");
        };
        let inked = pixels.chunks_exact(4).any(|pixel| pixel[0] < 128);
        assert!(inked, "glyph pixels must be darker than the page background");
    }
}
