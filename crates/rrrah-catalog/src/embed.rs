//! Embeds the XMP packet into containers where that is safe.
//!
//! Only containers with a documented, byte-addressable metadata slot are
//! touched: JPEG (APP1 segment carrying the XMP signature), PNG (`iTXt` chunk
//! with the `XML:com.adobe.xmp` keyword), WebP (`VP8X` + `XMP ` chunk), and
//! classic 32-bit TIFF/DNG (IFD0 tag `700` / `0x02BC`, rewritten append-only).
//! Proprietary camera RAW (CR2/CR3/NEF/ARW/ORF/PEF/RW2/…), `BigTIFF` and
//! HEIC/AVIF are deliberately refused — the caller keeps using a sidecar there.
//!
//! The file is rebuilt around the metadata slot only: every other segment,
//! chunk and entropy-coded byte is copied verbatim.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::missing_errors_doc,
    clippy::single_match_else,
    clippy::trivially_copy_pass_by_ref
)]

use std::{fs, io::Read, ops::Range, path::Path};

use crate::{
    error::{CatalogError, io_error},
    tags::TagSet,
    xmp,
};

const XMP_SIGNATURE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXIF_SIGNATURE: &[u8] = b"Exif\0\0";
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
    Webp,
    Tiff { is_dng: bool },
}

enum RenderOutcome {
    Embedded(Vec<u8>),
    Unchanged,
    Unsupported,
}

/// Embeds tags into `path` when the container supports it. The packet is
/// merged with an existing embedded packet first, so foreign properties and
/// keywords survive.
pub fn embed(path: &Path, tags: &TagSet) -> Result<EmbedOutcome, CatalogError> {
    let Some(container) = sniff(path)? else {
        return Ok(EmbedOutcome::Unsupported);
    };
    let bytes = read_bounded(path)?;
    let rendered = match container {
        Container::Jpeg => render_jpeg(&bytes, tags),
        Container::Png => render_png(&bytes, tags),
        Container::Webp => render_webp(&bytes, tags),
        Container::Tiff { is_dng } => render_tiff(&bytes, tags, is_dng),
    }
    .map_err(|error| CatalogError::Invalid(format!("{}: {error:?}", path.display())))?;
    let rendered = match rendered {
        RenderOutcome::Unsupported => return Ok(EmbedOutcome::Unsupported),
        RenderOutcome::Unchanged => return Ok(EmbedOutcome::Unchanged),
        RenderOutcome::Embedded(bytes) => bytes,
    };
    crate::fsutil::write_atomic_durable(path, &rendered, "embed")?;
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
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return Ok(Some(Container::Webp));
    }
    if header.len() >= 8 {
        let classic_tiff = header.starts_with(b"II\x2A\x00") || header.starts_with(b"MM\x00\x2A");
        let is_cr2 = header.len() >= 12 && &header[8..12] == b"CR\x02\x00";
        if classic_tiff && !is_cr2 {
            let ext = path
                .extension()
                .and_then(|value| value.to_str())
                .map(str::to_ascii_lowercase);
            if let Some(ext) = ext.as_deref()
                && matches!(ext, "tif" | "tiff" | "dng")
            {
                return Ok(Some(Container::Tiff { is_dng: ext == "dng" }));
            }
        }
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

fn prepare_xmp_packet(existing: Option<&str>, tags: &TagSet) -> Result<Option<String>, EmbedError> {
    if let Some(existing) = existing
        && xmp::packet_is_current(existing, tags).map_err(EmbedError::Invalid)?
    {
        return Ok(None);
    }
    xmp::render(tags, existing).map(Some).map_err(EmbedError::Invalid)
}

fn jpeg_exif_range(bytes: &[u8], segments: &[JpegSegment]) -> Option<Range<usize>> {
    segments.iter().find_map(|segment| {
        if segment.marker != 0xE1 {
            return None;
        }
        let payload = segment.payload_start;
        let end_of_signature = payload.checked_add(EXIF_SIGNATURE.len())?;
        if bytes.get(payload..end_of_signature)? != EXIF_SIGNATURE {
            return None;
        }
        Some(end_of_signature..segment.end)
    })
}

fn jpeg_exif_segment(tiff_bytes: &[u8]) -> Result<Vec<u8>, EmbedError> {
    let payload_length = 2usize
        .checked_add(EXIF_SIGNATURE.len())
        .and_then(|len| len.checked_add(tiff_bytes.len()))
        .ok_or_else(|| EmbedError::TooLarge {
            limit: usize::from(u16::MAX),
            actual: usize::MAX,
        })?;
    let length = u16::try_from(payload_length).map_err(|_| EmbedError::TooLarge {
        limit: usize::from(u16::MAX),
        actual: payload_length,
    })?;
    let mut segment = Vec::with_capacity(2 + payload_length);
    segment.extend_from_slice(&[0xFF, 0xE1]);
    segment.extend_from_slice(&length.to_be_bytes());
    segment.extend_from_slice(EXIF_SIGNATURE);
    segment.extend_from_slice(tiff_bytes);
    Ok(segment)
}

fn render_jpeg(bytes: &[u8], tags: &TagSet) -> Result<RenderOutcome, EmbedError> {
    let segments = jpeg_segments(bytes)?;
    // APP11 ("JP") carries ISO 19566-5 JUMBF boxes (used by C2PA Content Credentials).
    if segments.iter().any(|segment| {
        segment.marker == 0xEB && bytes.get(segment.payload_start..segment.payload_start + 2) == Some(b"JP")
    }) {
        return Ok(RenderOutcome::Unsupported);
    }
    let exif_range = jpeg_exif_range(bytes, &segments);
    let target_gps = tags.gps.and_then(|(lat, lon)| encode_exif_gps(lat, lon));
    let new_exif: Option<(Range<usize>, Vec<u8>)> = match target_gps {
        Some(gps) => {
            if let Some(range) = &exif_range {
                match update_exif_tiff_gps(&bytes[range.clone()], gps)? {
                    Some(updated_tiff) => {
                        let seg_start = range.start - 4 - EXIF_SIGNATURE.len();
                        Some((seg_start..range.end, jpeg_exif_segment(&updated_tiff)?))
                    }
                    None => None,
                }
            } else {
                let tiff = build_minimal_exif_tiff(gps)?;
                let insert_at = 2.min(bytes.len());
                Some((insert_at..insert_at, jpeg_exif_segment(&tiff)?))
            }
        }
        None => None,
    };

    let packet_range = jpeg_packet_range(bytes, &segments);
    let existing = match &packet_range {
        Some(range) => Some(
            std::str::from_utf8(&bytes[range.clone()])
                .map_err(|_| EmbedError::Invalid("existing JPEG XMP packet is not valid UTF-8".into()))?,
        ),
        None => None,
    };
    let xmp_packet = prepare_xmp_packet(existing, tags)?;
    if xmp_packet.is_none() && new_exif.is_none() {
        return Ok(RenderOutcome::Unchanged);
    }

    let mut edits: Vec<(Range<usize>, Vec<u8>)> = Vec::with_capacity(2);
    // Push EXIF before XMP so equal insertion offsets preserve canonical EXIF -> XMP order.
    if let Some(exif_edit) = new_exif {
        edits.push(exif_edit);
    }
    if let Some(packet) = xmp_packet {
        let segment = jpeg_xmp_segment(&packet)?;
        let edit_range = match packet_range {
            Some(range) => (range.start - 4 - XMP_SIGNATURE.len())..range.end,
            None => {
                let insertion = jpeg_insertion_offset(&segments, bytes.len());
                insertion..insertion
            }
        };
        edits.push((edit_range, segment));
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));

    let extra: usize = edits.iter().map(|(_, data)| data.len()).sum();
    let mut output = Vec::with_capacity(bytes.len() + extra);
    let mut cursor = 0usize;
    for (range, replacement) in edits {
        output.extend_from_slice(&bytes[cursor..range.start]);
        output.extend_from_slice(&replacement);
        cursor = range.end;
    }
    output.extend_from_slice(&bytes[cursor..]);
    Ok(RenderOutcome::Embedded(output))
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
        data.starts_with(PNG_XMP_KEYWORD) && data.get(PNG_XMP_KEYWORD.len()) == Some(&0u8)
    })
}

fn png_packet_range(bytes: &[u8], chunk: &PngChunk) -> Option<Range<usize>> {
    let data = &bytes[chunk.data_start..chunk.data_end];
    let text = itxt_text_range(data)?;
    Some(chunk.data_start + text.start..chunk.data_start + text.end)
}

fn render_png(bytes: &[u8], tags: &TagSet) -> Result<RenderOutcome, EmbedError> {
    let chunks = png_chunks(bytes)?;
    // PNG `caBX` carries C2PA JUMBF manifests.
    if chunks.iter().any(|chunk| chunk.kind == *b"caBX") {
        return Ok(RenderOutcome::Unsupported);
    }
    let xmp_chunk = png_xmp_chunk(bytes, &chunks).cloned();
    let packet_range = match &xmp_chunk {
        Some(chunk) => Some(png_packet_range(bytes, chunk).ok_or_else(|| {
            EmbedError::Invalid("existing PNG XMP iTXt chunk is compressed or malformed".into())
        })?),
        None => None,
    };
    let existing = match &packet_range {
        Some(range) => Some(
            std::str::from_utf8(&bytes[range.clone()])
                .map_err(|_| EmbedError::Invalid("existing PNG XMP packet is not valid UTF-8".into()))?,
        ),
        None => None,
    };
    let Some(packet) = prepare_xmp_packet(existing, tags)? else {
        return Ok(RenderOutcome::Unchanged);
    };
    let chunk = png_itxt_chunk(&packet);
    let mut output = Vec::with_capacity(bytes.len() + chunk.len());
    if let Some(existing_chunk) = &xmp_chunk {
        output.extend_from_slice(&bytes[..existing_chunk.start]);
        output.extend_from_slice(&chunk);
        output.extend_from_slice(&bytes[existing_chunk.end..]);
    } else {
        let insertion = chunks
            .iter()
            .find(|chunk| chunk.kind == *b"IDAT" || chunk.kind == *b"IEND")
            .map_or(bytes.len(), |chunk| chunk.start);
        output.extend_from_slice(&bytes[..insertion]);
        output.extend_from_slice(&chunk);
        output.extend_from_slice(&bytes[insertion..]);
    }
    Ok(RenderOutcome::Embedded(output))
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
    let crc = crc32(&chunk[4..]);
    chunk.extend_from_slice(&crc.to_be_bytes());
    chunk
}

#[derive(Debug, Clone)]
struct WebpChunk {
    fourcc: [u8; 4],
    payload_start: usize,
    payload_end: usize,
    end: usize,
}

fn webp_chunks(bytes: &[u8]) -> Result<Vec<WebpChunk>, EmbedError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(EmbedError::Invalid("not a WebP RIFF container".into()));
    }
    let riff_size = usize::try_from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
        .map_err(|_| EmbedError::Invalid("WebP RIFF size overflow".into()))?;
    let expected_len = riff_size
        .checked_add(8)
        .ok_or_else(|| EmbedError::Invalid("WebP RIFF size overflow".into()))?;
    if expected_len != bytes.len() {
        return Err(EmbedError::Invalid("WebP RIFF size mismatch".into()));
    }
    let mut chunks = Vec::new();
    let mut offset = 12usize;
    while offset < bytes.len() {
        if offset + 8 > bytes.len() {
            return Err(EmbedError::Invalid("truncated WebP chunk header".into()));
        }
        let mut fourcc = [0u8; 4];
        fourcc.copy_from_slice(&bytes[offset..offset + 4]);
        let size = usize::try_from(u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]))
        .map_err(|_| EmbedError::Invalid("WebP chunk size overflow".into()))?;
        let payload_start = offset + 8;
        let payload_end = payload_start
            .checked_add(size)
            .ok_or_else(|| EmbedError::Invalid("WebP chunk size overflow".into()))?;
        let end = payload_end
            .checked_add(size & 1)
            .ok_or_else(|| EmbedError::Invalid("WebP chunk padding overflow".into()))?;
        if end > bytes.len() {
            return Err(EmbedError::Invalid("WebP chunk overruns the file".into()));
        }
        chunks.push(WebpChunk {
            fourcc,
            payload_start,
            payload_end,
            end,
        });
        offset = end;
    }
    Ok(chunks)
}

fn webp_canvas_info(bytes: &[u8], chunks: &[WebpChunk]) -> Result<(u32, u32, bool), EmbedError> {
    let has_alph_chunk = chunks.iter().any(|c| c.fourcc == *b"ALPH");
    for chunk in chunks {
        let payload = &bytes[chunk.payload_start..chunk.payload_end];
        if chunk.fourcc == *b"VP8 " {
            if payload.len() < 10 || payload[3..6] != [0x9d, 0x01, 0x2a] {
                return Err(EmbedError::Invalid("invalid VP8 keyframe header".into()));
            }
            let width = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
            if width == 0 || height == 0 {
                return Err(EmbedError::Invalid("empty VP8 dimensions".into()));
            }
            return Ok((width, height, has_alph_chunk));
        }
        if chunk.fourcc == *b"VP8L" {
            if payload.len() < 5 || payload[0] != 0x2f {
                return Err(EmbedError::Invalid("invalid VP8L header".into()));
            }
            let bits = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            let has_alpha = ((bits >> 28) & 1) != 0;
            return Ok((width, height, has_alpha));
        }
    }
    Err(EmbedError::Invalid("WebP has no VP8X, VP8, or VP8L chunk".into()))
}

fn push_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) -> Result<(), EmbedError> {
    let size =
        u32::try_from(payload.len()).map_err(|_| EmbedError::Invalid("WebP chunk exceeds 4 GiB".into()))?;
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        out.push(0);
    }
    Ok(())
}

fn render_webp(bytes: &[u8], tags: &TagSet) -> Result<RenderOutcome, EmbedError> {
    let chunks = webp_chunks(bytes)?;
    if chunks
        .iter()
        .any(|chunk| chunk.fourcc == *b"C2PA" || chunk.fourcc == *b"JUMB")
    {
        return Ok(RenderOutcome::Unsupported);
    }
    let existing_xmp = chunks.iter().find(|chunk| chunk.fourcc == *b"XMP ");
    let existing = match existing_xmp {
        Some(chunk) => Some(
            std::str::from_utf8(&bytes[chunk.payload_start..chunk.payload_end])
                .map_err(|_| EmbedError::Invalid("existing WebP XMP packet is not valid UTF-8".into()))?,
        ),
        None => None,
    };
    let Some(packet) = prepare_xmp_packet(existing, tags)? else {
        return Ok(RenderOutcome::Unchanged);
    };
    let has_vp8x = chunks.iter().any(|chunk| chunk.fourcc == *b"VP8X");
    let mut output = Vec::with_capacity(bytes.len() + packet.len() + 32);
    output.extend_from_slice(b"RIFF");
    output.extend_from_slice(&[0u8; 4]);
    output.extend_from_slice(b"WEBP");
    if !has_vp8x {
        let (width, height, has_alpha) = webp_canvas_info(bytes, &chunks)?;
        let w = (width - 1).to_le_bytes();
        let h = (height - 1).to_le_bytes();
        let flags = 0x04 | if has_alpha { 0x10 } else { 0x00 };
        let vp8x = [flags, 0, 0, 0, w[0], w[1], w[2], h[0], h[1], h[2]];
        push_riff_chunk(&mut output, b"VP8X", &vp8x)?;
    }
    let mut wrote_xmp = false;
    for chunk in &chunks {
        let payload = &bytes[chunk.payload_start..chunk.payload_end];
        if chunk.fourcc == *b"VP8X" {
            if payload.len() != 10 {
                return Err(EmbedError::Invalid("VP8X chunk must be 10 bytes".into()));
            }
            let mut updated = [0u8; 10];
            updated.copy_from_slice(payload);
            updated[0] |= 0x04;
            push_riff_chunk(&mut output, b"VP8X", &updated)?;
        } else if chunk.fourcc == *b"XMP " {
            if !wrote_xmp {
                push_riff_chunk(&mut output, b"XMP ", packet.as_bytes())?;
                wrote_xmp = true;
            }
        } else {
            output.extend_from_slice(&bytes[chunk.payload_start - 8..chunk.end]);
        }
    }
    if !wrote_xmp {
        push_riff_chunk(&mut output, b"XMP ", packet.as_bytes())?;
    }
    let riff_size = u32::try_from(output.len() - 8)
        .map_err(|_| EmbedError::Invalid("WebP output exceeds 4 GiB".into()))?;
    output[4..8].copy_from_slice(&riff_size.to_le_bytes());
    Ok(RenderOutcome::Embedded(output))
}

const TIFF_TAG_XMP: u16 = 700;
const TIFF_TAG_GPS_IFD: u16 = 0x8825;
const TIFF_TAG_DNG_VERSION: u16 = 0xC612;
const TIFF_TAG_C2PA_JUMBF: u16 = 0xC7D5;
const TIFF_TYPE_BYTE: u16 = 1;
const TIFF_TYPE_ASCII: u16 = 2;
const TIFF_TYPE_LONG: u16 = 4;
const TIFF_TYPE_RATIONAL: u16 = 5;
const TIFF_TYPE_UNDEFINED: u16 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExifGps {
    lat_ref: u8,
    lat_dms: [(u32, u32); 3],
    lon_ref: u8,
    lon_dms: [(u32, u32); 3],
}

fn dms_rationals(abs_deg: f64) -> [(u32, u32); 3] {
    // Round in ten-thousandths of an arcsecond so seconds never roll over to 60.0000.
    let total_units = (abs_deg * 3600.0 * 10_000.0).round() as u64;
    let deg = total_units / 36_000_000;
    let rem = total_units % 36_000_000;
    let min = rem / 600_000;
    let sec_units = rem % 600_000;
    [(deg as u32, 1), (min as u32, 1), (sec_units as u32, 10_000)]
}

fn encode_exif_gps(lat: f64, lon: f64) -> Option<ExifGps> {
    if !lat.is_finite()
        || !lon.is_finite()
        || !(-90.0..=90.0).contains(&lat)
        || !(-180.0..=180.0).contains(&lon)
    {
        return None;
    }
    Some(ExifGps {
        lat_ref: if lat < 0.0 { b'S' } else { b'N' },
        lat_dms: dms_rationals(lat.abs()),
        lon_ref: if lon < 0.0 { b'W' } else { b'E' },
        lon_dms: dms_rationals(lon.abs()),
    })
}

fn read_gps_rationals(bytes: &[u8], endian: TiffEndian, entry: &TiffEntry) -> Option<[(u32, u32); 3]> {
    if entry.ty != TIFF_TYPE_RATIONAL || entry.count != 3 {
        return None;
    }
    let offset = usize::try_from(endian.read_u32(&entry.raw_value)).ok()?;
    let end = offset.checked_add(24)?;
    let slice = bytes.get(offset..end)?;
    Some([
        (endian.read_u32(&slice[0..4]), endian.read_u32(&slice[4..8])),
        (endian.read_u32(&slice[8..12]), endian.read_u32(&slice[12..16])),
        (endian.read_u32(&slice[16..20]), endian.read_u32(&slice[20..24])),
    ])
}

fn read_exif_gps(bytes: &[u8], endian: TiffEndian, ifd0_entries: &[TiffEntry]) -> Option<ExifGps> {
    let gps_ptr = ifd0_entries.iter().find(|entry| entry.tag == TIFF_TAG_GPS_IFD)?;
    if gps_ptr.ty != TIFF_TYPE_LONG || gps_ptr.count != 1 {
        return None;
    }
    let offset = usize::try_from(endian.read_u32(&gps_ptr.raw_value)).ok()?;
    let count_end = offset.checked_add(2)?;
    let count_slice = bytes.get(offset..count_end)?;
    let count = usize::from(endian.read_u16(count_slice));
    let entries_end = count_end.checked_add(count.checked_mul(12)?)?;
    if entries_end > bytes.len() {
        return None;
    }
    let mut lat_ref = None;
    let mut lat_dms = None;
    let mut lon_ref = None;
    let mut lon_dms = None;
    for idx in 0..count {
        let pos = count_end + idx * 12;
        let mut raw_value = [0u8; 4];
        raw_value.copy_from_slice(&bytes[pos + 8..pos + 12]);
        let entry = TiffEntry {
            tag: endian.read_u16(&bytes[pos..pos + 2]),
            ty: endian.read_u16(&bytes[pos + 2..pos + 4]),
            count: endian.read_u32(&bytes[pos + 4..pos + 8]),
            raw_value,
        };
        match entry.tag {
            0x0001 if entry.ty == TIFF_TYPE_ASCII && entry.count >= 1 => {
                lat_ref = Some(entry.raw_value[0]);
            }
            0x0002 => lat_dms = read_gps_rationals(bytes, endian, &entry),
            0x0003 if entry.ty == TIFF_TYPE_ASCII && entry.count >= 1 => {
                lon_ref = Some(entry.raw_value[0]);
            }
            0x0004 => lon_dms = read_gps_rationals(bytes, endian, &entry),
            _ => {}
        }
    }
    Some(ExifGps {
        lat_ref: lat_ref?,
        lat_dms: lat_dms?,
        lon_ref: lon_ref?,
        lon_dms: lon_dms?,
    })
}

fn append_gps_ifd(out: &mut Vec<u8>, endian: TiffEndian, gps: ExifGps) -> Result<u32, EmbedError> {
    if out.len() & 1 == 1 {
        out.push(0);
    }
    let gps_ifd_offset = u32::try_from(out.len()).map_err(|_| EmbedError::TooLarge {
        limit: u32::MAX as usize,
        actual: out.len(),
    })?;
    // 2 (count) + 5 * 12 (entries) + 4 (next IFD) = 66 bytes.
    let lat_data_offset = gps_ifd_offset
        .checked_add(66)
        .ok_or_else(|| EmbedError::Invalid("GPS IFD offset overflow".into()))?;
    let lon_data_offset = lat_data_offset
        .checked_add(24)
        .ok_or_else(|| EmbedError::Invalid("GPS IFD offset overflow".into()))?;
    let final_len = out
        .len()
        .checked_add(66 + 48)
        .ok_or_else(|| EmbedError::Invalid("GPS IFD size overflow".into()))?;
    if final_len > u32::MAX as usize {
        return Err(EmbedError::TooLarge {
            limit: u32::MAX as usize,
            actual: final_len,
        });
    }
    out.extend_from_slice(&endian.write_u16(5));
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, raw_value: [u8; 4]| {
        buf.extend_from_slice(&endian.write_u16(tag));
        buf.extend_from_slice(&endian.write_u16(ty));
        buf.extend_from_slice(&endian.write_u32(count));
        buf.extend_from_slice(&raw_value);
    };
    push_entry(out, 0x0000, TIFF_TYPE_BYTE, 4, [2, 2, 0, 0]);
    push_entry(out, 0x0001, TIFF_TYPE_ASCII, 2, [gps.lat_ref, 0, 0, 0]);
    push_entry(
        out,
        0x0002,
        TIFF_TYPE_RATIONAL,
        3,
        endian.write_u32(lat_data_offset),
    );
    push_entry(out, 0x0003, TIFF_TYPE_ASCII, 2, [gps.lon_ref, 0, 0, 0]);
    push_entry(
        out,
        0x0004,
        TIFF_TYPE_RATIONAL,
        3,
        endian.write_u32(lon_data_offset),
    );
    out.extend_from_slice(&endian.write_u32(0));
    for (num, den) in gps.lat_dms.into_iter().chain(gps.lon_dms) {
        out.extend_from_slice(&endian.write_u32(num));
        out.extend_from_slice(&endian.write_u32(den));
    }
    Ok(gps_ifd_offset)
}

fn build_minimal_exif_tiff(gps: ExifGps) -> Result<Vec<u8>, EmbedError> {
    let endian = TiffEndian::Little;
    let mut out = Vec::with_capacity(8 + 2 + 12 + 4 + 66 + 48);
    out.extend_from_slice(b"II\x2A\x00");
    out.extend_from_slice(&endian.write_u32(8));
    out.extend_from_slice(&endian.write_u16(1));
    out.extend_from_slice(&endian.write_u16(TIFF_TAG_GPS_IFD));
    out.extend_from_slice(&endian.write_u16(TIFF_TYPE_LONG));
    out.extend_from_slice(&endian.write_u32(1));
    out.extend_from_slice(&endian.write_u32(26));
    out.extend_from_slice(&endian.write_u32(0));
    let _ = append_gps_ifd(&mut out, endian, gps)?;
    Ok(out)
}

fn update_exif_tiff_gps(tiff_bytes: &[u8], gps: ExifGps) -> Result<Option<Vec<u8>>, EmbedError> {
    let (endian, entries, next_ifd_offset) = parse_tiff_ifd0(tiff_bytes)?;
    if read_exif_gps(tiff_bytes, endian, &entries) == Some(gps) {
        return Ok(None);
    }
    let mut out = tiff_bytes.to_vec();
    let gps_ifd_offset = append_gps_ifd(&mut out, endian, gps)?;
    let mut new_entries: Vec<TiffEntry> = entries
        .into_iter()
        .filter(|entry| entry.tag != TIFF_TAG_GPS_IFD)
        .collect();
    new_entries.push(TiffEntry {
        tag: TIFF_TAG_GPS_IFD,
        ty: TIFF_TYPE_LONG,
        count: 1,
        raw_value: endian.write_u32(gps_ifd_offset),
    });
    new_entries.sort_by_key(|entry| entry.tag);
    append_tiff_ifd0(&mut out, endian, &new_entries, next_ifd_offset)?;
    Ok(Some(out))
}

fn append_tiff_ifd0(
    out: &mut Vec<u8>,
    endian: TiffEndian,
    entries: &[TiffEntry],
    next_ifd_offset: u32,
) -> Result<(), EmbedError> {
    if out.len() & 1 == 1 {
        out.push(0);
    }
    let new_count = u16::try_from(entries.len()).map_err(|_| EmbedError::TooLarge {
        limit: u16::MAX as usize,
        actual: entries.len(),
    })?;
    let ifd_size = 2usize
        .checked_add(entries.len().saturating_mul(12))
        .and_then(|value| value.checked_add(4))
        .ok_or_else(|| EmbedError::Invalid("TIFF IFD0 size overflow".into()))?;
    let final_len = out
        .len()
        .checked_add(ifd_size)
        .ok_or_else(|| EmbedError::Invalid("TIFF output size overflow".into()))?;
    if final_len > u32::MAX as usize {
        return Err(EmbedError::TooLarge {
            limit: u32::MAX as usize,
            actual: final_len,
        });
    }
    let new_ifd_offset = u32::try_from(out.len()).map_err(|_| EmbedError::TooLarge {
        limit: u32::MAX as usize,
        actual: out.len(),
    })?;
    out.extend_from_slice(&endian.write_u16(new_count));
    for entry in entries {
        out.extend_from_slice(&endian.write_u16(entry.tag));
        out.extend_from_slice(&endian.write_u16(entry.ty));
        out.extend_from_slice(&endian.write_u32(entry.count));
        out.extend_from_slice(&entry.raw_value);
    }
    out.extend_from_slice(&endian.write_u32(next_ifd_offset));
    out[4..8].copy_from_slice(&endian.write_u32(new_ifd_offset));
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TiffEndian {
    Little,
    Big,
}

impl TiffEndian {
    fn from_magic(header: &[u8]) -> Option<Self> {
        if header.starts_with(b"II\x2A\x00") {
            Some(Self::Little)
        } else if header.starts_with(b"MM\x00\x2A") {
            Some(Self::Big)
        } else {
            None
        }
    }

    fn read_u16(self, bytes: &[u8]) -> u16 {
        let raw = [bytes[0], bytes[1]];
        match self {
            Self::Little => u16::from_le_bytes(raw),
            Self::Big => u16::from_be_bytes(raw),
        }
    }

    fn read_u32(self, bytes: &[u8]) -> u32 {
        let raw = [bytes[0], bytes[1], bytes[2], bytes[3]];
        match self {
            Self::Little => u32::from_le_bytes(raw),
            Self::Big => u32::from_be_bytes(raw),
        }
    }

    fn write_u16(self, value: u16) -> [u8; 2] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    fn write_u32(self, value: u32) -> [u8; 4] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TiffEntry {
    tag: u16,
    ty: u16,
    count: u32,
    raw_value: [u8; 4],
}

fn parse_tiff_ifd0(bytes: &[u8]) -> Result<(TiffEndian, Vec<TiffEntry>, u32), EmbedError> {
    if bytes.len() < 8 {
        return Err(EmbedError::Invalid("truncated TIFF header".into()));
    }
    let endian = TiffEndian::from_magic(&bytes[0..4])
        .ok_or_else(|| EmbedError::Invalid("not a classic 32-bit TIFF header".into()))?;
    if bytes.len() >= 12 && &bytes[8..12] == b"CR\x02\x00" {
        return Err(EmbedError::Invalid("refusing Canon CR2 RAW container".into()));
    }
    let ifd0_offset = usize::try_from(endian.read_u32(&bytes[4..8]))
        .map_err(|_| EmbedError::Invalid("TIFF IFD0 offset overflow".into()))?;
    let count_end = ifd0_offset
        .checked_add(2)
        .ok_or_else(|| EmbedError::Invalid("TIFF IFD0 offset overflow".into()))?;
    if ifd0_offset < 8 || count_end > bytes.len() {
        return Err(EmbedError::Invalid("TIFF IFD0 offset out of bounds".into()));
    }
    let entry_count = usize::from(endian.read_u16(&bytes[ifd0_offset..count_end]));
    let entries_bytes = entry_count
        .checked_mul(12)
        .ok_or_else(|| EmbedError::Invalid("TIFF IFD0 entry table overflow".into()))?;
    let next_ifd_pos = count_end
        .checked_add(entries_bytes)
        .ok_or_else(|| EmbedError::Invalid("TIFF IFD0 entry table overflow".into()))?;
    let ifd_end = next_ifd_pos
        .checked_add(4)
        .ok_or_else(|| EmbedError::Invalid("TIFF IFD0 next pointer overflow".into()))?;
    if ifd_end > bytes.len() {
        return Err(EmbedError::Invalid("truncated TIFF IFD0 table".into()));
    }
    let mut entries = Vec::with_capacity(entry_count);
    for idx in 0..entry_count {
        let pos = count_end + idx * 12;
        let mut raw_value = [0u8; 4];
        raw_value.copy_from_slice(&bytes[pos + 8..pos + 12]);
        entries.push(TiffEntry {
            tag: endian.read_u16(&bytes[pos..pos + 2]),
            ty: endian.read_u16(&bytes[pos + 2..pos + 4]),
            count: endian.read_u32(&bytes[pos + 4..pos + 8]),
            raw_value,
        });
    }
    let next_ifd_offset = endian.read_u32(&bytes[next_ifd_pos..ifd_end]);
    Ok((endian, entries, next_ifd_offset))
}

fn tiff_entry_bytes<'a>(
    bytes: &'a [u8],
    endian: TiffEndian,
    entry: &'a TiffEntry,
) -> Result<&'a [u8], EmbedError> {
    if entry.ty != TIFF_TYPE_BYTE && entry.ty != TIFF_TYPE_UNDEFINED {
        return Err(EmbedError::Invalid(format!(
            "existing TIFF XMP tag 700 has unexpected field type {}",
            entry.ty
        )));
    }
    let count = usize::try_from(entry.count)
        .map_err(|_| EmbedError::Invalid("TIFF XMP tag count overflow".into()))?;
    if count <= 4 {
        return Ok(&entry.raw_value[..count]);
    }
    let offset = usize::try_from(endian.read_u32(&entry.raw_value))
        .map_err(|_| EmbedError::Invalid("TIFF XMP tag offset overflow".into()))?;
    let end = offset
        .checked_add(count)
        .ok_or_else(|| EmbedError::Invalid("TIFF XMP tag span overflow".into()))?;
    if end > bytes.len() {
        return Err(EmbedError::Invalid("TIFF XMP tag overruns the file".into()));
    }
    Ok(&bytes[offset..end])
}

fn render_tiff(bytes: &[u8], tags: &TagSet, is_dng: bool) -> Result<RenderOutcome, EmbedError> {
    let (endian, entries, next_ifd_offset) = parse_tiff_ifd0(bytes)?;
    if is_dng && !entries.iter().any(|entry| entry.tag == TIFF_TAG_DNG_VERSION) {
        return Err(EmbedError::Invalid(
            "file has .dng extension without DNGVersion tag".into(),
        ));
    }
    if entries.iter().any(|entry| entry.tag == TIFF_TAG_C2PA_JUMBF) {
        return Ok(RenderOutcome::Unsupported);
    }
    let existing = match entries.iter().find(|entry| entry.tag == TIFF_TAG_XMP) {
        Some(entry) => {
            let raw = tiff_entry_bytes(bytes, endian, entry)?;
            let end = raw.iter().rposition(|&b| b != 0).map_or(0, |pos| pos + 1);
            let trimmed = &raw[..end];
            let text = std::str::from_utf8(trimmed)
                .map_err(|_| EmbedError::Invalid("existing TIFF XMP packet is not valid UTF-8".into()))?;
            (!text.trim().is_empty()).then_some(text)
        }
        None => None,
    };
    let target_gps = tags.gps.and_then(|(lat, lon)| encode_exif_gps(lat, lon));
    let gps_update = target_gps.filter(|gps| read_exif_gps(bytes, endian, &entries) != Some(*gps));
    let xmp_packet = prepare_xmp_packet(existing, tags)?;
    if xmp_packet.is_none() && gps_update.is_none() {
        return Ok(RenderOutcome::Unchanged);
    }

    let mut out = bytes.to_vec();
    if out.len() & 1 == 1 {
        out.push(0);
    }
    let mut new_entries = entries;
    if let Some(packet) = xmp_packet {
        let packet_bytes = packet.as_bytes();
        let packet_len = u32::try_from(packet_bytes.len()).map_err(|_| EmbedError::TooLarge {
            limit: u32::MAX as usize,
            actual: packet_bytes.len(),
        })?;
        let mut raw_value = [0u8; 4];
        if packet_bytes.len() <= 4 {
            raw_value[..packet_bytes.len()].copy_from_slice(packet_bytes);
        } else {
            let xmp_offset = u32::try_from(out.len()).map_err(|_| EmbedError::TooLarge {
                limit: u32::MAX as usize,
                actual: out.len(),
            })?;
            raw_value = endian.write_u32(xmp_offset);
            out.extend_from_slice(packet_bytes);
            if out.len() & 1 == 1 {
                out.push(0);
            }
        }
        new_entries.retain(|entry| entry.tag != TIFF_TAG_XMP);
        new_entries.push(TiffEntry {
            tag: TIFF_TAG_XMP,
            ty: TIFF_TYPE_BYTE,
            count: packet_len,
            raw_value,
        });
    }
    if let Some(gps) = gps_update {
        let gps_ifd_offset = append_gps_ifd(&mut out, endian, gps)?;
        new_entries.retain(|entry| entry.tag != TIFF_TAG_GPS_IFD);
        new_entries.push(TiffEntry {
            tag: TIFF_TAG_GPS_IFD,
            ty: TIFF_TYPE_LONG,
            count: 1,
            raw_value: endian.write_u32(gps_ifd_offset),
        });
    }
    new_entries.sort_by_key(|entry| entry.tag);
    append_tiff_ifd0(&mut out, endian, &new_entries, next_ifd_offset)?;
    Ok(RenderOutcome::Embedded(out))
}

const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = make_crc32_table();

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc = CRC32_TABLE[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8);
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
            removed_flat_keywords: Vec::new(),
            removed_hierarchical: Vec::new(),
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

    fn webp_bytes() -> Vec<u8> {
        let image: image::ImageBuffer<image::Rgba<u8>, Vec<u8>> =
            image::ImageBuffer::from_fn(16, 12, |x, y| {
                image::Rgba([(x * 9) as u8, (y * 11) as u8, 200, 255])
            });
        let mut cursor = Cursor::new(Vec::new());
        image::codecs::webp::WebPEncoder::new_lossless(&mut cursor)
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

    #[test]
    fn rejects_non_utf8_existing_xmp_packet() {
        let directory = tempfile::tempdir().unwrap();
        let mut bytes = jpeg_bytes();
        let bad_payload = [XMP_SIGNATURE, &[0xFF, 0xFE, b'<', 0x00]].concat();
        let seg_len = u16::try_from(2 + bad_payload.len()).unwrap();
        let mut seg = vec![0xFF, 0xE1];
        seg.extend_from_slice(&seg_len.to_be_bytes());
        seg.extend_from_slice(&bad_payload);
        bytes.splice(2..2, seg);
        let path = temp_image(directory.path(), "bad_xmp.jpg", &bytes);
        let err = embed(&path, &tags(2021, "Tbilisi", "sea")).unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
    }

    #[test]
    fn webp_embedding_stays_decodable_and_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let path = temp_image(directory.path(), "photo.webp", &webp_bytes());
        assert!(is_supported(&path).unwrap());
        let outcome = embed(&path, &tags(2024, "Tbilisi", "sea")).unwrap();
        assert!(matches!(outcome, EmbedOutcome::Embedded { .. }), "{outcome:?}");
        let bytes = fs::read(&path).unwrap();
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP)
            .expect("decodes after WebP XMP embedding");
        assert_eq!((decoded.width(), decoded.height()), (16, 12));
        let chunks = webp_chunks(&bytes).unwrap();
        let vp8x = chunks.iter().find(|c| c.fourcc == *b"VP8X").expect("VP8X chunk");
        assert_ne!(bytes[vp8x.payload_start] & 0x04, 0, "XMP flag must be set");
        assert!(chunks.iter().any(|c| c.fourcc == *b"XMP "));
        assert_eq!(
            embed(&path, &tags(2024, "Tbilisi", "sea")).unwrap(),
            EmbedOutcome::Unchanged
        );
    }

    #[test]
    fn webp_reembedding_merges_and_rejects_non_utf8_xmp() {
        let directory = tempfile::tempdir().unwrap();
        let path = temp_image(directory.path(), "merge.webp", &webp_bytes());
        embed(&path, &tags(2021, "Tbilisi", "first")).unwrap();
        embed(&path, &tags(2022, "Batumi", "second")).unwrap();
        let bytes = fs::read(&path).unwrap();
        let chunks = webp_chunks(&bytes).unwrap();
        let xmp = chunks.iter().find(|c| c.fourcc == *b"XMP ").unwrap();
        let packet = std::str::from_utf8(&bytes[xmp.payload_start..xmp.payload_end]).unwrap();
        assert!(packet.contains("first") && packet.contains("second"), "{packet}");
        assert!(
            packet.contains("<photoshop:City>Batumi</photoshop:City>"),
            "{packet}"
        );

        let mut bad = bytes.clone();
        bad[xmp.payload_start] = 0xFF;
        bad[xmp.payload_start + 1] = 0xFE;
        let bad_path = temp_image(directory.path(), "bad.webp", &bad);
        let err = embed(&bad_path, &tags(2022, "Batumi", "third")).unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
    }

    fn tiff_rgb_image() -> image::ImageBuffer<image::Rgb<u8>, Vec<u8>> {
        image::ImageBuffer::from_fn(16, 12, |x, y| {
            image::Rgb([(x * 13) as u8, (y * 17) as u8, ((x + y) * 7) as u8])
        })
    }

    fn tiff_bytes_le() -> Vec<u8> {
        let image = tiff_rgb_image();
        let mut cursor = Cursor::new(Vec::new());
        image::codecs::tiff::TiffEncoder::new(&mut cursor)
            .write_image(image.as_raw(), 16, 12, ExtendedColorType::Rgb8)
            .unwrap();
        cursor.into_inner()
    }

    fn minimal_be_tiff_2x2() -> (Vec<u8>, Vec<u8>) {
        // 2x2 uncompressed RGB8 TIFF in big-endian byte order.
        let pixels = vec![
            255, 0, 0, 0, 255, 0, // row 0
            0, 0, 255, 255, 255, 0, // row 1
        ];
        let mut out = Vec::new();
        out.extend_from_slice(b"MM\x00\x2A");
        out.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset
        let entry_count = 9u16;
        out.extend_from_slice(&entry_count.to_be_bytes());
        let data_start = 8u32 + 2 + u32::from(entry_count) * 12 + 4;
        let bps_offset = data_start;
        let strip_offset = bps_offset + 6;
        let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, raw: [u8; 4]| {
            buf.extend_from_slice(&tag.to_be_bytes());
            buf.extend_from_slice(&ty.to_be_bytes());
            buf.extend_from_slice(&count.to_be_bytes());
            buf.extend_from_slice(&raw);
        };
        push_entry(&mut out, 256, 4, 1, 2u32.to_be_bytes()); // ImageWidth
        push_entry(&mut out, 257, 4, 1, 2u32.to_be_bytes()); // ImageLength
        push_entry(&mut out, 258, 3, 3, bps_offset.to_be_bytes()); // BitsPerSample
        push_entry(&mut out, 259, 3, 1, [0, 1, 0, 0]); // Compression = none
        push_entry(&mut out, 262, 3, 1, [0, 2, 0, 0]); // Photometric = RGB
        push_entry(&mut out, 273, 4, 1, strip_offset.to_be_bytes()); // StripOffsets
        push_entry(&mut out, 277, 3, 1, [0, 3, 0, 0]); // SamplesPerPixel
        push_entry(&mut out, 278, 4, 1, 2u32.to_be_bytes()); // RowsPerStrip
        push_entry(&mut out, 279, 4, 1, 12u32.to_be_bytes()); // StripByteCounts
        out.extend_from_slice(&0u32.to_be_bytes()); // next IFD
        assert_eq!(out.len(), bps_offset as usize);
        for _ in 0..3 {
            out.extend_from_slice(&8u16.to_be_bytes());
        }
        assert_eq!(out.len(), strip_offset as usize);
        out.extend_from_slice(&pixels);
        (out, pixels)
    }

    fn minimal_dng_bytes(include_dng_version: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"II\x2A\x00");
        out.extend_from_slice(&8u32.to_le_bytes());
        let count = if include_dng_version { 2u16 } else { 1u16 };
        out.extend_from_slice(&count.to_le_bytes());
        // ImageWidth = 1
        out.extend_from_slice(&256u16.to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        if include_dng_version {
            // DNGVersion = 1.4.0.0
            out.extend_from_slice(&TIFF_TAG_DNG_VERSION.to_le_bytes());
            out.extend_from_slice(&TIFF_TYPE_BYTE.to_le_bytes());
            out.extend_from_slice(&4u32.to_le_bytes());
            out.extend_from_slice(&[1, 4, 0, 0]);
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    fn read_tag_700(bytes: &[u8]) -> Option<Vec<u8>> {
        let (endian, entries, _) = parse_tiff_ifd0(bytes).unwrap();
        let entry = entries.iter().find(|e| e.tag == TIFF_TAG_XMP)?;
        Some(tiff_entry_bytes(bytes, endian, entry).unwrap().to_vec())
    }

    #[test]
    fn tiff_embedding_stays_decodable_and_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let original = tiff_rgb_image();
        let path = temp_image(directory.path(), "photo.tif", &tiff_bytes_le());
        assert!(is_supported(&path).unwrap());
        let outcome = embed(&path, &tags(2024, "Tbilisi", "sea")).unwrap();
        assert!(matches!(outcome, EmbedOutcome::Embedded { .. }), "{outcome:?}");
        let bytes = fs::read(&path).unwrap();
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Tiff)
            .expect("decodes little-endian TIFF after XMP embed")
            .to_rgb8();
        assert_eq!(decoded.dimensions(), (16, 12));
        assert_eq!(decoded.as_raw(), original.as_raw());
        let (_, entries, _) = parse_tiff_ifd0(&bytes).unwrap();
        assert!(entries.windows(2).all(|w| w[0].tag < w[1].tag));
        let len_after_first = bytes.len();
        assert_eq!(
            embed(&path, &tags(2024, "Tbilisi", "sea")).unwrap(),
            EmbedOutcome::Unchanged
        );
        assert_eq!(fs::read(&path).unwrap().len(), len_after_first);

        let (be_bytes, be_pixels) = minimal_be_tiff_2x2();
        let be_path = temp_image(directory.path(), "photo_be.tiff", &be_bytes);
        assert!(is_supported(&be_path).unwrap());
        let be_outcome = embed(&be_path, &tags(2025, "Batumi", "sunset")).unwrap();
        assert!(
            matches!(be_outcome, EmbedOutcome::Embedded { .. }),
            "{be_outcome:?}"
        );
        let be_after = fs::read(&be_path).unwrap();
        let be_decoded = image::load_from_memory_with_format(&be_after, image::ImageFormat::Tiff)
            .expect("decodes big-endian TIFF after XMP embed")
            .to_rgb8();
        assert_eq!(be_decoded.dimensions(), (2, 2));
        assert_eq!(be_decoded.as_raw(), &be_pixels);
        assert_eq!(
            embed(&be_path, &tags(2025, "Batumi", "sunset")).unwrap(),
            EmbedOutcome::Unchanged
        );
    }

    #[test]
    fn tiff_reembedding_merges_and_rejects_non_utf8_xmp() {
        let directory = tempfile::tempdir().unwrap();
        let path = temp_image(directory.path(), "merge.tiff", &tiff_bytes_le());
        embed(&path, &tags(2021, "Tbilisi", "first")).unwrap();
        embed(&path, &tags(2022, "Batumi", "second")).unwrap();
        let bytes = fs::read(&path).unwrap();
        let raw_xmp = read_tag_700(&bytes).expect("tag 700");
        let packet = std::str::from_utf8(&raw_xmp).unwrap();
        assert!(packet.contains("first") && packet.contains("second"), "{packet}");
        assert!(
            packet.contains("<photoshop:City>Batumi</photoshop:City>"),
            "{packet}"
        );

        let (endian, entries, _) = parse_tiff_ifd0(&bytes).unwrap();
        let xmp_entry = entries.iter().find(|e| e.tag == TIFF_TAG_XMP).unwrap();
        let xmp_offset = endian.read_u32(&xmp_entry.raw_value) as usize;
        let mut bad = bytes.clone();
        bad[xmp_offset] = 0xFF;
        bad[xmp_offset + 1] = 0xFE;
        let bad_path = temp_image(directory.path(), "bad.tiff", &bad);
        let err = embed(&bad_path, &tags(2022, "Batumi", "third")).unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
    }

    #[test]
    fn dng_embedding_writes_tag_700_and_refuses_tiff_based_raws() {
        let directory = tempfile::tempdir().unwrap();
        let dng_path = temp_image(directory.path(), "sample.dng", &minimal_dng_bytes(true));
        assert!(is_supported(&dng_path).unwrap());
        let outcome = embed(&dng_path, &tags(2024, "Kazbegi", "mountain")).unwrap();
        assert!(matches!(outcome, EmbedOutcome::Embedded { .. }), "{outcome:?}");
        let after = fs::read(&dng_path).unwrap();
        let (_, entries, _) = parse_tiff_ifd0(&after).unwrap();
        assert!(entries.windows(2).all(|w| w[0].tag < w[1].tag));
        let packet = String::from_utf8(read_tag_700(&after).expect("DNG tag 700")).unwrap();
        assert!(packet.contains("mountain"), "{packet}");
        assert_eq!(
            embed(&dng_path, &tags(2024, "Kazbegi", "mountain")).unwrap(),
            EmbedOutcome::Unchanged
        );

        let fake_dng = temp_image(directory.path(), "fake.dng", &minimal_dng_bytes(false));
        let err = embed(&fake_dng, &tags(2024, "Kazbegi", "mountain")).unwrap_err();
        assert!(err.to_string().contains("DNGVersion"), "{err}");

        for (name, bytes) in [
            (
                "photo.cr2",
                b"II\x2A\x00\x10\x00\x00\x00CR\x02\x00\x00\x00\x00\x00".to_vec(),
            ),
            (
                "photo.nef",
                b"MM\x00\x2A\x00\x00\x00\x08\x00\x00\x00\x00".to_vec(),
            ),
            (
                "photo.arw",
                b"II\x2A\x00\x08\x00\x00\x00\x00\x00\x00\x00".to_vec(),
            ),
            ("big.tif", b"II\x2B\x00\x08\x00\x00\x00\x00\x00\x00\x00".to_vec()),
        ] {
            let path = temp_image(directory.path(), name, &bytes);
            assert!(!is_supported(&path).unwrap(), "{name}");
            assert_eq!(
                embed(&path, &tags(2024, "Tbilisi", "sea")).unwrap(),
                EmbedOutcome::Unsupported,
                "{name}"
            );
            assert_eq!(fs::read(&path).unwrap(), bytes, "{name} must be untouched");
        }
    }

    #[test]
    fn c2pa_signed_containers_are_refused_without_touching_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let edit_tags = tags(2024, "Tbilisi", "signed");

        // JPEG with APP11 ("JP") JUMBF segment.
        let mut jpeg = jpeg_bytes();
        let mut app11 = vec![0xFF, 0xEB, 0x00, 0x06, b'J', b'P', 0x00, 0x00];
        jpeg.splice(2..2, app11.drain(..));

        // PNG with `caBX` chunk before IEND.
        let mut png = png_bytes();
        let iend_pos = png.len() - 12;
        let mut cabx = Vec::new();
        cabx.extend_from_slice(&4u32.to_be_bytes());
        cabx.extend_from_slice(b"caBX");
        cabx.extend_from_slice(b"jumb");
        let crc = crc32(&cabx[4..]);
        cabx.extend_from_slice(&crc.to_be_bytes());
        png.splice(iend_pos..iend_pos, cabx);

        // WebP with `C2PA` chunk.
        let mut webp = webp_bytes();
        push_riff_chunk(&mut webp, b"C2PA", b"jumb").unwrap();
        let riff_len = u32::try_from(webp.len() - 8).unwrap();
        webp[4..8].copy_from_slice(&riff_len.to_le_bytes());

        // TIFF with IFD0 tag 0xC7D5 (C2PA JUMBF).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II\x2A\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&TIFF_TAG_C2PA_JUMBF.to_le_bytes());
        tiff.extend_from_slice(&TIFF_TYPE_BYTE.to_le_bytes());
        tiff.extend_from_slice(&4u32.to_le_bytes());
        tiff.extend_from_slice(b"jumb");
        tiff.extend_from_slice(&0u32.to_le_bytes());

        for (name, bytes) in [
            ("signed.jpg", jpeg),
            ("signed.png", png),
            ("signed.webp", webp),
            ("signed.tif", tiff),
        ] {
            let path = temp_image(directory.path(), name, &bytes);
            assert_eq!(
                embed(&path, &edit_tags).unwrap(),
                EmbedOutcome::Unsupported,
                "{name}"
            );
            assert_eq!(fs::read(&path).unwrap(), bytes, "{name} must be untouched");
        }
    }

    #[test]
    fn tiff_edge_cases_multipage_undefined_inline_and_corrupt_offset() {
        let directory = tempfile::tempdir().unwrap();
        let edit_tags = tags(2024, "Tbilisi", "edge");

        // 1. Multi-page TIFF: next_ifd_offset points to a second IFD; both survive.
        let mut multipage = Vec::new();
        multipage.extend_from_slice(b"II\x2A\x00");
        multipage.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at 8
        let ifd1_offset = 8u32 + 2 + 12 + 4; // 26
        multipage.extend_from_slice(&1u16.to_le_bytes()); // IFD0 count
        multipage.extend_from_slice(&256u16.to_le_bytes()); // ImageWidth = 1
        multipage.extend_from_slice(&4u16.to_le_bytes());
        multipage.extend_from_slice(&1u32.to_le_bytes());
        multipage.extend_from_slice(&1u32.to_le_bytes());
        multipage.extend_from_slice(&ifd1_offset.to_le_bytes());
        assert_eq!(multipage.len(), ifd1_offset as usize);
        let ifd1_bytes = {
            let mut b = Vec::new();
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&256u16.to_le_bytes());
            b.extend_from_slice(&4u16.to_le_bytes());
            b.extend_from_slice(&1u32.to_le_bytes());
            b.extend_from_slice(&2u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b
        };
        multipage.extend_from_slice(&ifd1_bytes);
        let mp_path = temp_image(directory.path(), "multi.tif", &multipage);
        embed(&mp_path, &edit_tags).unwrap();
        let mp_after = fs::read(&mp_path).unwrap();
        let (_, _, next_after) = parse_tiff_ifd0(&mp_after).unwrap();
        assert_eq!(next_after, ifd1_offset);
        assert_eq!(
            &mp_after[ifd1_offset as usize..ifd1_offset as usize + ifd1_bytes.len()],
            ifd1_bytes.as_slice()
        );

        // 2. Existing tag 700 with type UNDEFINED (7) and trailing NUL padding.
        let initial_xmp = crate::xmp::render(&tags(2020, "Old", "keep"), None).unwrap();
        let mut padded_xmp = initial_xmp.into_bytes();
        padded_xmp.extend_from_slice(b"\0\0");
        let mut undef = Vec::new();
        undef.extend_from_slice(b"II\x2A\x00");
        undef.extend_from_slice(&8u32.to_le_bytes());
        let xmp_off = 8u32 + 2 + 12 + 4;
        undef.extend_from_slice(&1u16.to_le_bytes());
        undef.extend_from_slice(&TIFF_TAG_XMP.to_le_bytes());
        undef.extend_from_slice(&TIFF_TYPE_UNDEFINED.to_le_bytes());
        undef.extend_from_slice(&(padded_xmp.len() as u32).to_le_bytes());
        undef.extend_from_slice(&xmp_off.to_le_bytes());
        undef.extend_from_slice(&0u32.to_le_bytes());
        undef.extend_from_slice(&padded_xmp);
        let undef_path = temp_image(directory.path(), "undef.tif", &undef);
        assert!(matches!(
            embed(&undef_path, &edit_tags).unwrap(),
            EmbedOutcome::Embedded { .. }
        ));
        let merged = String::from_utf8(read_tag_700(&fs::read(&undef_path).unwrap()).unwrap()).unwrap();
        assert!(merged.contains("keep") && merged.contains("edge"), "{merged}");
        assert_eq!(embed(&undef_path, &edit_tags).unwrap(), EmbedOutcome::Unchanged);

        // 3. Inline tag 700 (count <= 4).
        let mut inline = Vec::new();
        inline.extend_from_slice(b"II\x2A\x00");
        inline.extend_from_slice(&8u32.to_le_bytes());
        inline.extend_from_slice(&1u16.to_le_bytes());
        inline.extend_from_slice(&TIFF_TAG_XMP.to_le_bytes());
        inline.extend_from_slice(&TIFF_TYPE_BYTE.to_le_bytes());
        inline.extend_from_slice(&4u32.to_le_bytes());
        inline.extend_from_slice(b"    ");
        inline.extend_from_slice(&0u32.to_le_bytes());
        let inline_path = temp_image(directory.path(), "inline.tif", &inline);
        assert!(matches!(
            embed(&inline_path, &edit_tags).unwrap(),
            EmbedOutcome::Embedded { .. }
        ));
        let inline_xmp = String::from_utf8(read_tag_700(&fs::read(&inline_path).unwrap()).unwrap()).unwrap();
        assert!(inline_xmp.contains("edge"), "{inline_xmp}");

        // 4. Out-of-bounds tag 700 offset is refused without modifying the file.
        let mut corrupt = Vec::new();
        corrupt.extend_from_slice(b"II\x2A\x00");
        corrupt.extend_from_slice(&8u32.to_le_bytes());
        corrupt.extend_from_slice(&1u16.to_le_bytes());
        corrupt.extend_from_slice(&TIFF_TAG_XMP.to_le_bytes());
        corrupt.extend_from_slice(&TIFF_TYPE_BYTE.to_le_bytes());
        corrupt.extend_from_slice(&64u32.to_le_bytes());
        corrupt.extend_from_slice(&9999u32.to_le_bytes());
        corrupt.extend_from_slice(&0u32.to_le_bytes());
        let corrupt_path = temp_image(directory.path(), "corrupt.tif", &corrupt);
        let err = embed(&corrupt_path, &edit_tags).unwrap_err();
        assert!(err.to_string().contains("overruns the file"), "{err}");
        assert_eq!(fs::read(&corrupt_path).unwrap(), corrupt);
    }

    #[test]
    fn jpeg_and_tiff_embed_exif_gps_ifd_and_stay_idempotent() {
        let directory = tempfile::tempdir().unwrap();

        // JPEG without prior EXIF gets Exif APP1 before XMP APP1, then updates in place.
        let jpeg_path = temp_image(directory.path(), "gps.jpg", &jpeg_bytes());
        let first_tags = tags(2024, "Tbilisi", "gps");
        assert!(matches!(
            embed(&jpeg_path, &first_tags).unwrap(),
            EmbedOutcome::Embedded { .. }
        ));
        let first_bytes = fs::read(&jpeg_path).unwrap();
        let decoded = image::load_from_memory_with_format(&first_bytes, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (32, 24));
        let segs = jpeg_segments(&first_bytes).unwrap();
        let exif_range = jpeg_exif_range(&first_bytes, &segs).expect("EXIF APP1");
        let xmp_range = jpeg_packet_range(&first_bytes, &segs).expect("XMP APP1");
        assert!(exif_range.start < xmp_range.start, "EXIF APP1 precedes XMP APP1");
        let (endian, entries, _) = parse_tiff_ifd0(&first_bytes[exif_range.clone()]).unwrap();
        assert_eq!(
            read_exif_gps(&first_bytes[exif_range], endian, &entries),
            encode_exif_gps(41.6938, 44.8015)
        );
        assert_eq!(embed(&jpeg_path, &first_tags).unwrap(), EmbedOutcome::Unchanged);

        let mut south_west = tags(2024, "Sydney", "gps");
        south_west.gps = Some((-33.8688, -151.2093));
        assert!(matches!(
            embed(&jpeg_path, &south_west).unwrap(),
            EmbedOutcome::Embedded { .. }
        ));
        let updated_bytes = fs::read(&jpeg_path).unwrap();
        assert!(image::load_from_memory_with_format(&updated_bytes, image::ImageFormat::Jpeg).is_ok());
        let segs2 = jpeg_segments(&updated_bytes).unwrap();
        let exif_range2 = jpeg_exif_range(&updated_bytes, &segs2).expect("EXIF APP1");
        let (endian2, entries2, _) = parse_tiff_ifd0(&updated_bytes[exif_range2.clone()]).unwrap();
        let parsed2 = read_exif_gps(&updated_bytes[exif_range2], endian2, &entries2).unwrap();
        assert_eq!(parsed2.lat_ref, b'S');
        assert_eq!(parsed2.lon_ref, b'W');
        assert_eq!(parsed2, encode_exif_gps(-33.8688, -151.2093).unwrap());
        assert_eq!(embed(&jpeg_path, &south_west).unwrap(), EmbedOutcome::Unchanged);

        // Both LE and BE TIFF get GPS IFD tag 0x8825 alongside tag 700.
        let (be_bytes, be_pixels) = minimal_be_tiff_2x2();
        for (name, raw, expected_dims, expected_pixels) in [
            (
                "gps_le.tif",
                tiff_bytes_le(),
                (16, 12),
                tiff_rgb_image().into_raw(),
            ),
            ("gps_be.tiff", be_bytes, (2, 2), be_pixels),
        ] {
            let path = temp_image(directory.path(), name, &raw);
            assert!(matches!(
                embed(&path, &first_tags).unwrap(),
                EmbedOutcome::Embedded { .. }
            ));
            let after = fs::read(&path).unwrap();
            let decoded = image::load_from_memory_with_format(&after, image::ImageFormat::Tiff)
                .unwrap()
                .to_rgb8();
            assert_eq!(decoded.dimensions(), expected_dims, "{name}");
            assert_eq!(decoded.as_raw(), &expected_pixels, "{name}");
            let (endian, entries, _) = parse_tiff_ifd0(&after).unwrap();
            assert!(entries.windows(2).all(|w| w[0].tag < w[1].tag), "{name}");
            assert!(entries.iter().any(|e| e.tag == TIFF_TAG_XMP), "{name}");
            assert_eq!(
                read_exif_gps(&after, endian, &entries),
                encode_exif_gps(41.6938, 44.8015),
                "{name}"
            );
            assert_eq!(
                embed(&path, &first_tags).unwrap(),
                EmbedOutcome::Unchanged,
                "{name}"
            );
        }
    }
}
