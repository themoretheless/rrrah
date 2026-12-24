//! Seek-based bounded TIFF/DNG metadata compaction and storage-plan model.
//!
//! Compacting only the TIFF directory graph and known DNG metadata tags lets
//! metadata probing and tile planning avoid reading sensor pixel payloads or
//! large embedded previews/MakerNotes from disk.

use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Seek, SeekFrom},
};

use super::{
    Compression, DngError, DngMetadata, DngParseTimings, MAX_DIRECTORIES, MAX_DIRECTORY_DEPTH,
    TAG_ACTIVE_AREA, TAG_AS_SHOT_NEUTRAL, TAG_BITS_PER_SAMPLE, TAG_BLACK_LEVEL, TAG_BLACK_LEVEL_DELTA_H,
    TAG_BLACK_LEVEL_DELTA_V, TAG_BLACK_LEVEL_REPEAT_DIM, TAG_CALIBRATION_ILLUMINANT_1,
    TAG_CALIBRATION_ILLUMINANT_2, TAG_CFA_LAYOUT, TAG_CFA_PATTERN, TAG_CFA_PLANE_COLOR,
    TAG_CFA_REPEAT_PATTERN_DIM, TAG_COLOR_MATRIX_1, TAG_COLOR_MATRIX_2, TAG_COMPRESSION,
    TAG_DEFAULT_CROP_ORIGIN, TAG_DEFAULT_CROP_SIZE, TAG_DNG_BACKWARD_VERSION, TAG_DNG_VERSION,
    TAG_FILL_ORDER, TAG_IMAGE_LENGTH, TAG_IMAGE_WIDTH, TAG_LINEARIZATION_TABLE, TAG_MAKE, TAG_MODEL,
    TAG_NEW_SUBFILE_TYPE, TAG_ORIENTATION, TAG_PHOTOMETRIC_INTERPRETATION, TAG_PLANAR_CONFIGURATION,
    TAG_PREDICTOR, TAG_ROWS_PER_STRIP, TAG_SAMPLES_PER_PIXEL, TAG_STRIP_BYTE_COUNTS, TAG_STRIP_OFFSETS,
    TAG_SUB_IFDS, TAG_TILE_BYTE_COUNTS, TAG_TILE_LENGTH, TAG_TILE_OFFSETS, TAG_TILE_WIDTH,
    TAG_UNIQUE_CAMERA_MODEL, TAG_WHITE_LEVEL, lossless_storage,
    tiff::{ByteOrder, FieldType, Limits as TiffLimits, TiffError, Variant, parse_header},
    uncompressed,
};

/// Hard ceiling on compacted TIFF metadata read by [`compact_tiff_metadata`].
pub(crate) const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;

/// Byte range of a single independent DNG strip or tile in the source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRange {
    pub offset: u64,
    pub length: u64,
}

/// Validated DNG strip or tile layout pointing into the source file without
/// holding pixel bytes in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DngStoragePlan {
    Strips {
        rows_per_strip: u32,
        segments: Vec<SegmentRange>,
    },
    Tiles {
        tile_width: u32,
        tile_height: u32,
        segments: Vec<SegmentRange>,
    },
}

impl DngStoragePlan {
    #[must_use]
    pub fn segments(&self) -> &[SegmentRange] {
        match self {
            Self::Strips { segments, .. } | Self::Tiles { segments, .. } => segments,
        }
    }
}

/// Parsed DNG sensor metadata and validated byte-range storage layout.
///
/// Built without reading or allocating sensor pixel payloads; can be used for
/// zero-mosaic metadata probing and targeted tile/strip reading.
#[derive(Debug, Clone)]
pub struct DngTilePlan {
    pub(crate) byte_order: ByteOrder,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) sample_count: usize,
    pub(crate) stored_bits_per_sample: u8,
    pub(crate) output_bits_per_sample: u8,
    pub(crate) compression: Compression,
    pub(crate) parse_timings: DngParseTimings,
    pub(crate) metadata: DngMetadata,
    pub(crate) storage: DngStoragePlan,
}

/// Decoded rectangular region of a DNG sensor plane read directly via
/// seek-based strip/tile access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTileRegion {
    /// Requested + halo clamped origin X in full-sensor pixel coordinates.
    pub x: u32,
    /// Requested + halo clamped origin Y in full-sensor pixel coordinates.
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Row-major sensor samples with length `width * height`.
    pub pixels: Vec<u16>,
    /// Number of TIFF strips or tiles read and decoded from the reader.
    pub segments_read: usize,
    /// Total packed/compressed bytes read from the reader for those segments.
    pub bytes_read: u64,
}

impl DngTilePlan {
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn sample_count(&self) -> usize {
        self.sample_count
    }

    #[must_use]
    pub const fn stored_bits_per_sample(&self) -> u8 {
        self.stored_bits_per_sample
    }

    #[must_use]
    pub const fn output_bits_per_sample(&self) -> u8 {
        self.output_bits_per_sample
    }

    #[must_use]
    pub const fn storage(&self) -> &DngStoragePlan {
        &self.storage
    }

    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.storage.segments().len()
    }

    #[must_use]
    pub const fn is_uncompressed(&self) -> bool {
        matches!(self.compression, Compression::Uncompressed)
    }

    #[must_use]
    pub const fn is_lossless_jpeg(&self) -> bool {
        matches!(self.compression, Compression::LosslessJpeg)
    }

    /// Computes the clamped `(region, segment_indices)` covering `viewport`
    /// expanded by `halo` pixels on each side.
    #[must_use]
    pub fn segments_for_viewport(
        &self,
        viewport: rrrah_core::Rect,
        halo: u32,
    ) -> (rrrah_core::Rect, Vec<usize>) {
        if viewport.width == 0 || viewport.height == 0 || self.width == 0 || self.height == 0 {
            let x = viewport.x.min(self.width);
            let y = viewport.y.min(self.height);
            return (rrrah_core::Rect::new(x, y, 0, 0), Vec::new());
        }
        let x0 = viewport.x.saturating_sub(halo).min(self.width);
        let y0 = viewport.y.saturating_sub(halo).min(self.height);
        let x1 = viewport
            .x
            .saturating_add(viewport.width)
            .saturating_add(halo)
            .min(self.width);
        let y1 = viewport
            .y
            .saturating_add(viewport.height)
            .saturating_add(halo)
            .min(self.height);
        if x1 <= x0 || y1 <= y0 {
            return (rrrah_core::Rect::new(x0, y0, 0, 0), Vec::new());
        }
        let region = rrrah_core::Rect::new(x0, y0, x1 - x0, y1 - y0);
        let indices = match &self.storage {
            DngStoragePlan::Strips {
                rows_per_strip,
                segments,
            } => {
                let first = (y0 / *rows_per_strip) as usize;
                let last = ((y1 - 1) / *rows_per_strip) as usize;
                let last_clamped = last.min(segments.len().saturating_sub(1));
                (first..=last_clamped).collect()
            }
            DngStoragePlan::Tiles {
                tile_width,
                tile_height,
                segments,
            } => {
                let cols = self.width.div_ceil(*tile_width) as usize;
                let tx0 = (x0 / *tile_width) as usize;
                let tx1 = ((x1 - 1) / *tile_width) as usize;
                let ty0 = (y0 / *tile_height) as usize;
                let ty1 = ((y1 - 1) / *tile_height) as usize;
                let mut out = Vec::with_capacity((ty1 - ty0 + 1) * (tx1 - tx0 + 1));
                for ty in ty0..=ty1 {
                    for tx in tx0..=tx1 {
                        let idx = ty * cols + tx;
                        if idx < segments.len() {
                            out.push(idx);
                        }
                    }
                }
                out
            }
        };
        (region, indices)
    }

    /// Reads and decodes only the independent DNG strips/tiles intersecting
    /// `viewport` expanded by `halo`, allocating only `region.width * region.height`
    /// output samples and reusing a single scratch buffer across segments.
    ///
    /// Applies `LinearizationTable` (when present) exclusively to the returned
    /// region and honors `cancelled` between segments, rows, and LUT chunks.
    #[allow(clippy::too_many_lines)]
    pub fn decode_viewport<R: Read + Seek>(
        &self,
        reader: &mut R,
        viewport: rrrah_core::Rect,
        halo: u32,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DecodedTileRegion, DngError> {
        if self.compression == Compression::Vc5 {
            return Err(DngError::UnsupportedCompression { actual: 9 });
        }
        if cancelled() {
            return Err(DngError::Cancelled { row: 0 });
        }
        let (region, seg_indices) = self.segments_for_viewport(viewport, halo);
        if region.width == 0 || region.height == 0 || seg_indices.is_empty() {
            return Ok(DecodedTileRegion {
                x: region.x,
                y: region.y,
                width: 0,
                height: 0,
                pixels: Vec::new(),
                segments_read: 0,
                bytes_read: 0,
            });
        }

        let reg_x0 = usize::try_from(region.x).map_err(|_| DngError::ArithmeticOverflow("viewport x"))?;
        let reg_y0 = usize::try_from(region.y).map_err(|_| DngError::ArithmeticOverflow("viewport y"))?;
        let reg_w =
            usize::try_from(region.width).map_err(|_| DngError::ArithmeticOverflow("viewport width"))?;
        let reg_h =
            usize::try_from(region.height).map_err(|_| DngError::ArithmeticOverflow("viewport height"))?;
        let reg_x1 = reg_x0
            .checked_add(reg_w)
            .ok_or(DngError::ArithmeticOverflow("viewport right"))?;
        let reg_y1 = reg_y0
            .checked_add(reg_h)
            .ok_or(DngError::ArithmeticOverflow("viewport bottom"))?;
        let pixel_count = reg_w
            .checked_mul(reg_h)
            .ok_or(DngError::ArithmeticOverflow("viewport sample count"))?;
        let img_w = usize::try_from(self.width).map_err(|_| DngError::ArithmeticOverflow("image width"))?;
        let img_h = usize::try_from(self.height).map_err(|_| DngError::ArithmeticOverflow("image height"))?;

        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(pixel_count)
            .map_err(|_| DngError::AllocationFailed {
                elements: pixel_count,
            })?;
        pixels.resize(pixel_count, 0);

        let mut scratch: Vec<u8> = Vec::new();
        let mut decoded_row: Vec<u16> = Vec::new();
        let mut bytes_read = 0_u64;
        let segments = self.storage.segments();

        for &index in &seg_indices {
            let seg = segments[index];
            let seg_len = usize::try_from(seg.length).map_err(|_| DngError::SegmentRange {
                offset: seg.offset,
                count: seg.length,
            })?;

            // Geometry of this strip or tile in full-sensor pixel coordinates.
            let (seg_x0, seg_y0, seg_w, seg_h) = match &self.storage {
                DngStoragePlan::Strips { rows_per_strip, .. } => {
                    let rps = usize::try_from(*rows_per_strip)
                        .map_err(|_| DngError::ArithmeticOverflow("rows per strip"))?;
                    let first_row = index
                        .checked_mul(rps)
                        .ok_or(DngError::ArithmeticOverflow("strip first row"))?;
                    let rows = rps.min(img_h.saturating_sub(first_row));
                    (0_usize, first_row, img_w, rows)
                }
                DngStoragePlan::Tiles {
                    tile_width,
                    tile_height,
                    ..
                } => {
                    let tw = usize::try_from(*tile_width)
                        .map_err(|_| DngError::ArithmeticOverflow("tile width"))?;
                    let th = usize::try_from(*tile_height)
                        .map_err(|_| DngError::ArithmeticOverflow("tile height"))?;
                    let cols = img_w.div_ceil(tw);
                    let tx = index % cols;
                    let ty = index / cols;
                    let first_x = tx
                        .checked_mul(tw)
                        .ok_or(DngError::ArithmeticOverflow("tile first x"))?;
                    let first_y = ty
                        .checked_mul(th)
                        .ok_or(DngError::ArithmeticOverflow("tile first y"))?;
                    (first_x, first_y, tw, th)
                }
            };

            if cancelled() {
                return Err(DngError::Cancelled { row: seg_y0 });
            }

            if scratch.len() < seg_len {
                let grow = seg_len - scratch.len();
                scratch
                    .try_reserve_exact(grow)
                    .map_err(|_| DngError::AllocationFailed { elements: seg_len })?;
                scratch.resize(seg_len, 0);
            }
            reader.seek(SeekFrom::Start(seg.offset))?;
            reader.read_exact(&mut scratch[..seg_len])?;
            bytes_read = bytes_read.saturating_add(seg.length);
            let seg_bytes = &scratch[..seg_len];

            let overlap_x0 = seg_x0.max(reg_x0);
            let overlap_x1 = seg_x0.saturating_add(seg_w).min(img_w).min(reg_x1);
            let overlap_y0 = seg_y0.max(reg_y0);
            let overlap_y1 = seg_y0.saturating_add(seg_h).min(img_h).min(reg_y1);
            if overlap_x1 <= overlap_x0 || overlap_y1 <= overlap_y0 {
                continue;
            }
            let copy_w = overlap_x1 - overlap_x0;
            let dst_x = overlap_x0 - reg_x0;
            let src_x = overlap_x0 - seg_x0;

            match self.compression {
                Compression::Uncompressed => {
                    let row_bytes = uncompressed::packed_row_bytes(seg_w, self.stored_bits_per_sample)?;
                    let expected = row_bytes
                        .checked_mul(seg_h)
                        .ok_or(DngError::ArithmeticOverflow("uncompressed segment byte length"))?;
                    if seg_len != expected {
                        return Err(DngError::SegmentLength {
                            index,
                            expected,
                            actual: seg_len,
                        });
                    }
                    if decoded_row.len() != seg_w {
                        decoded_row.clear();
                        decoded_row
                            .try_reserve_exact(seg_w)
                            .map_err(|_| DngError::AllocationFailed { elements: seg_w })?;
                        decoded_row.resize(seg_w, 0);
                    }
                    for y in overlap_y0..overlap_y1 {
                        if cancelled() {
                            return Err(DngError::Cancelled { row: y });
                        }
                        let src_row = y - seg_y0;
                        let src_start = src_row * row_bytes;
                        uncompressed::decode_row(
                            &seg_bytes[src_start..src_start + row_bytes],
                            &mut decoded_row,
                            self.stored_bits_per_sample,
                            self.byte_order,
                        )?;
                        let dst_start = (y - reg_y0) * reg_w + dst_x;
                        pixels[dst_start..dst_start + copy_w]
                            .copy_from_slice(&decoded_row[src_x..src_x + copy_w]);
                    }
                }
                Compression::LosslessJpeg => {
                    let expected_samples = seg_w
                        .checked_mul(seg_h)
                        .ok_or(DngError::ArithmeticOverflow("JPEG segment sample count"))?;
                    let decoded = lossless_storage::decode_segment(
                        seg_bytes,
                        index,
                        self.stored_bits_per_sample,
                        expected_samples,
                        cancelled,
                        seg_y0,
                    )?;
                    lossless_storage::validate_segment(
                        index,
                        self.stored_bits_per_sample,
                        expected_samples,
                        &decoded,
                    )?;
                    for y in overlap_y0..overlap_y1 {
                        if cancelled() {
                            return Err(DngError::Cancelled { row: y });
                        }
                        let src_start = (y - seg_y0) * seg_w + src_x;
                        let dst_start = (y - reg_y0) * reg_w + dst_x;
                        pixels[dst_start..dst_start + copy_w]
                            .copy_from_slice(&decoded.samples[src_start..src_start + copy_w]);
                    }
                }
                Compression::Vc5 => return Err(DngError::UnsupportedCompression { actual: 9 }),
            }
        }

        if let Some(table) = self.metadata.linearization_table.as_deref() {
            let last_index = table.len() - 1;
            for (row, samples) in pixels.chunks_mut(reg_w).enumerate() {
                if cancelled() {
                    return Err(DngError::Cancelled { row: reg_y0 + row });
                }
                for sample in samples {
                    *sample = table[usize::from(*sample).min(last_index)];
                }
            }
        }

        Ok(DecodedTileRegion {
            x: region.x,
            y: region.y,
            width: region.width,
            height: region.height,
            pixels,
            segments_read: seg_indices.len(),
            bytes_read,
        })
    }
}

const fn is_known_metadata_tag(tag: u16) -> bool {
    matches!(
        tag,
        TAG_NEW_SUBFILE_TYPE
            | TAG_IMAGE_WIDTH
            | TAG_IMAGE_LENGTH
            | TAG_BITS_PER_SAMPLE
            | TAG_COMPRESSION
            | TAG_PHOTOMETRIC_INTERPRETATION
            | TAG_FILL_ORDER
            | TAG_MAKE
            | TAG_MODEL
            | TAG_STRIP_OFFSETS
            | TAG_ORIENTATION
            | TAG_SAMPLES_PER_PIXEL
            | TAG_ROWS_PER_STRIP
            | TAG_STRIP_BYTE_COUNTS
            | TAG_PLANAR_CONFIGURATION
            | TAG_PREDICTOR
            | TAG_TILE_WIDTH
            | TAG_TILE_LENGTH
            | TAG_TILE_OFFSETS
            | TAG_TILE_BYTE_COUNTS
            | TAG_SUB_IFDS
            | 339 // SampleFormat
            | TAG_CFA_REPEAT_PATTERN_DIM
            | TAG_CFA_PATTERN
            | TAG_DNG_VERSION
            | TAG_DNG_BACKWARD_VERSION
            | TAG_UNIQUE_CAMERA_MODEL
            | TAG_CFA_PLANE_COLOR
            | TAG_CFA_LAYOUT
            | TAG_LINEARIZATION_TABLE
            | TAG_BLACK_LEVEL_REPEAT_DIM
            | TAG_BLACK_LEVEL
            | TAG_BLACK_LEVEL_DELTA_H
            | TAG_BLACK_LEVEL_DELTA_V
            | TAG_WHITE_LEVEL
            | 50_718 // DefaultScale
            | TAG_DEFAULT_CROP_ORIGIN
            | TAG_DEFAULT_CROP_SIZE
            | TAG_COLOR_MATRIX_1
            | TAG_COLOR_MATRIX_2
            | 50_723 // CameraCalibration1
            | 50_724 // CameraCalibration2
            | 50_727 // AnalogBalance
            | TAG_AS_SHOT_NEUTRAL
            | TAG_CALIBRATION_ILLUMINANT_1
            | TAG_CALIBRATION_ILLUMINANT_2
            | TAG_ACTIVE_AREA
            | 50_964 // ForwardMatrix1
            | 50_965 // ForwardMatrix2
            | 51_008 // OpcodeList1
            | 51_009 // OpcodeList2
            | 51_022 // OpcodeList3
    )
}

enum CompactEntryValue {
    Bytes(Vec<u8>),
    SubIfds(Vec<u64>),
}

struct CompactEntry {
    tag: u16,
    field_type: FieldType,
    count: u64,
    value: CompactEntryValue,
}

struct CompactIfd {
    orig_offset: u64,
    entries: Vec<CompactEntry>,
    orig_next_ifd: u64,
}

fn read_exact_at<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    offset: u64,
    len: usize,
    context: &'static str,
) -> Result<Vec<u8>, DngError> {
    let len_u64 = u64::try_from(len).map_err(|_| TiffError::ArithmeticOverflow(context))?;
    let end = offset
        .checked_add(len_u64)
        .ok_or(TiffError::ArithmeticOverflow(context))?;
    if end > file_len {
        return Err(TiffError::Truncated {
            context,
            offset: usize::try_from(offset).unwrap_or(usize::MAX),
            needed: len,
            available: usize::try_from(file_len.saturating_sub(offset)).unwrap_or(usize::MAX),
        }
        .into());
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(len)
        .map_err(|_| DngError::AllocationFailed { elements: len })?;
    buf.resize(len, 0);
    reader.seek(SeekFrom::Start(offset))?;
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

fn decode_unsigned_values(
    tag: u16,
    field_type: FieldType,
    count: u64,
    encoded: &[u8],
    byte_order: ByteOrder,
) -> Result<Vec<u64>, TiffError> {
    let count_usize =
        usize::try_from(count).map_err(|_| TiffError::ArithmeticOverflow("unsigned value count"))?;
    let mut values = Vec::new();
    values
        .try_reserve_exact(count_usize)
        .map_err(|_| TiffError::AllocationFailed {
            elements: count_usize,
        })?;
    match field_type {
        FieldType::Byte => values.extend(encoded.iter().map(|v| u64::from(*v))),
        FieldType::Short => values.extend(encoded.chunks_exact(2).map(|b| u64::from(byte_order.u16(b)))),
        FieldType::Long | FieldType::Ifd => {
            values.extend(encoded.chunks_exact(4).map(|b| u64::from(byte_order.u32(b))))
        }
        FieldType::Long8 | FieldType::Ifd8 => {
            values.extend(encoded.chunks_exact(8).map(|b| byte_order.u64(b)));
        }
        actual => {
            return Err(TiffError::TypeMismatch {
                tag,
                expected: "BYTE, SHORT, LONG, IFD, LONG8, or IFD8",
                actual,
            });
        }
    }
    Ok(values)
}

fn check_metadata_budget(used: &mut usize, additional: usize) -> Result<(), DngError> {
    let next = used
        .checked_add(additional)
        .ok_or(DngError::ArithmeticOverflow("compacted TIFF metadata size"))?;
    if next > MAX_METADATA_BYTES {
        return Err(DngError::MetadataLimit {
            actual: next,
            limit: MAX_METADATA_BYTES,
        });
    }
    *used = next;
    Ok(())
}

/// Reads only the TIFF header, IFD tables, and known DNG metadata tag payloads
/// from `reader` (never touching strip/tile pixel data or large unknown blobs)
/// and repacks them into a self-contained TIFF/BigTIFF byte buffer capped at
/// [`MAX_METADATA_BYTES`].
///
/// `StripOffsets`, `TileOffsets`, `StripByteCounts`, and `TileByteCounts`
/// values are preserved verbatim so the caller can plan and seek directly to
/// pixel segments in the original file.
#[allow(clippy::too_many_lines)]
pub(super) fn compact_tiff_metadata<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Result<Vec<u8>, DngError> {
    let limits = TiffLimits::default();
    if file_len < 8 {
        return Err(TiffError::Truncated {
            context: "TIFF header",
            offset: 0,
            needed: 8,
            available: usize::try_from(file_len).unwrap_or(usize::MAX),
        }
        .into());
    }
    let prefix_len = usize::try_from(file_len.min(16)).unwrap_or(16);
    let prefix = read_exact_at(reader, file_len, 0, prefix_len, "TIFF header")?;
    let header = parse_header(&prefix)?;
    let byte_order = header.byte_order;
    let variant = header.variant;
    let count_width = variant.entry_count_width();
    let entry_width = variant.entry_width();
    let inline_width = variant.inline_width();
    let next_ifd_width = variant.next_ifd_width();
    let value_field_start = match variant {
        Variant::Classic => 8,
        Variant::BigTiff => 12,
    };

    let mut metadata_budget_used = variant.header_width();
    let mut queue = VecDeque::from([(header.first_ifd_offset, true, 0_usize)]);
    let mut seen: HashMap<u64, usize> = HashMap::new();
    let mut ifds: Vec<CompactIfd> = Vec::new();

    while let Some((orig_offset, is_top_level, depth)) = queue.pop_front() {
        if depth > MAX_DIRECTORY_DEPTH {
            return Err(DngError::DirectoryDepthLimit {
                actual: depth,
                limit: MAX_DIRECTORY_DEPTH,
            });
        }
        if seen.contains_key(&orig_offset) {
            return Err(DngError::DirectoryCycle { offset: orig_offset });
        }
        if ifds.len() >= MAX_DIRECTORIES {
            return Err(DngError::DirectoryLimit {
                limit: MAX_DIRECTORIES,
            });
        }
        let ifd_idx = ifds.len();
        seen.insert(orig_offset, ifd_idx);

        let count_bytes = read_exact_at(reader, file_len, orig_offset, count_width, "IFD entry count")?;
        let entry_count_u64 = match variant {
            Variant::Classic => u64::from(byte_order.u16(&count_bytes)),
            Variant::BigTiff => byte_order.u64(&count_bytes),
        };
        let entry_count =
            usize::try_from(entry_count_u64).map_err(|_| TiffError::ArithmeticOverflow("IFD entry count"))?;
        if entry_count > limits.max_entries_per_ifd {
            return Err(TiffError::EntryLimit {
                actual: entry_count,
                limit: limits.max_entries_per_ifd,
            }
            .into());
        }

        let entries_start = orig_offset
            .checked_add(count_width as u64)
            .ok_or(TiffError::ArithmeticOverflow("IFD entries start"))?;
        let table_bytes = entry_count
            .checked_mul(entry_width)
            .ok_or(TiffError::ArithmeticOverflow("IFD table byte length"))?;
        let table_and_next_len = table_bytes
            .checked_add(next_ifd_width)
            .ok_or(TiffError::ArithmeticOverflow("next IFD field end"))?;
        check_metadata_budget(
            &mut metadata_budget_used,
            count_width.saturating_add(table_and_next_len),
        )?;

        let table_buf = read_exact_at(
            reader,
            file_len,
            entries_start,
            table_and_next_len,
            "IFD table and next offset",
        )?;
        let next_bytes = &table_buf[table_bytes..table_and_next_len];
        let orig_next_ifd = match variant {
            Variant::Classic => u64::from(byte_order.u32(next_bytes)),
            Variant::BigTiff => byte_order.u64(next_bytes),
        };
        if !is_top_level && orig_next_ifd != 0 {
            return Err(DngError::SubIfdChain {
                offset: orig_offset,
                next: orig_next_ifd,
            });
        }

        let mut kept_entries = Vec::new();
        let mut sub_ifd_offsets_for_queue: Option<Vec<u64>> = None;
        let mut saw_sub_ifd_tag = false;

        for index in 0..entry_count {
            let entry_bytes = &table_buf[index * entry_width..(index + 1) * entry_width];
            let tag = byte_order.u16(&entry_bytes[0..2]);
            let type_code = byte_order.u16(&entry_bytes[2..4]);
            let field_type = FieldType::from_code(tag, type_code)?;
            let count = match variant {
                Variant::Classic => u64::from(byte_order.u32(&entry_bytes[4..8])),
                Variant::BigTiff => byte_order.u64(&entry_bytes[4..12]),
            };
            let byte_len_u64 = count
                .checked_mul(field_type.element_width())
                .ok_or(TiffError::ArithmeticOverflow("IFD value byte length"))?;
            let byte_len = usize::try_from(byte_len_u64)
                .map_err(|_| TiffError::ArithmeticOverflow("IFD value byte length"))?;
            if byte_len > limits.max_value_bytes {
                return Err(TiffError::ValueLimit {
                    tag,
                    actual: byte_len,
                    limit: limits.max_value_bytes,
                }
                .into());
            }

            let value_field = &entry_bytes[value_field_start..value_field_start + inline_width];
            let is_inline = byte_len <= inline_width;

            if tag == TAG_SUB_IFDS {
                if saw_sub_ifd_tag {
                    return Err(TiffError::DuplicateTag {
                        ifd_offset: orig_offset,
                        tag,
                    }
                    .into());
                }
                saw_sub_ifd_tag = true;
                let scheduled = ifds.len() + queue.len() + 1 + usize::from(orig_next_ifd != 0);
                let remaining = MAX_DIRECTORIES.saturating_sub(scheduled);
                if scheduled > MAX_DIRECTORIES || count > remaining as u64 {
                    return Err(DngError::DirectoryLimit {
                        limit: MAX_DIRECTORIES,
                    });
                }
                let raw_bytes = if is_inline {
                    value_field[..byte_len].to_vec()
                } else {
                    let value_offset = match variant {
                        Variant::Classic => u64::from(byte_order.u32(value_field)),
                        Variant::BigTiff => byte_order.u64(value_field),
                    };
                    check_metadata_budget(&mut metadata_budget_used, byte_len)?;
                    read_exact_at(reader, file_len, value_offset, byte_len, "IFD value")?
                };
                let offsets = decode_unsigned_values(tag, field_type, count, &raw_bytes, byte_order)?;
                for &sub_offset in &offsets {
                    if sub_offset == 0 {
                        return Err(DngError::ZeroSubIfdOffset { parent: orig_offset });
                    }
                }
                let out_type = match variant {
                    Variant::Classic => FieldType::Long,
                    Variant::BigTiff => FieldType::Long8,
                };
                sub_ifd_offsets_for_queue = Some(offsets.clone());
                kept_entries.push(CompactEntry {
                    tag,
                    field_type: out_type,
                    count: offsets.len() as u64,
                    value: CompactEntryValue::SubIfds(offsets),
                });
                continue;
            }

            if is_inline {
                kept_entries.push(CompactEntry {
                    tag,
                    field_type,
                    count,
                    value: CompactEntryValue::Bytes(value_field[..byte_len].to_vec()),
                });
                continue;
            }

            let value_offset = match variant {
                Variant::Classic => u64::from(byte_order.u32(value_field)),
                Variant::BigTiff => byte_order.u64(value_field),
            };
            let value_end = value_offset
                .checked_add(byte_len_u64)
                .ok_or(TiffError::ArithmeticOverflow("IFD value offset"))?;
            if value_end > file_len {
                return Err(TiffError::Truncated {
                    context: "IFD value",
                    offset: usize::try_from(value_offset).unwrap_or(usize::MAX),
                    needed: byte_len,
                    available: usize::try_from(file_len.saturating_sub(value_offset)).unwrap_or(usize::MAX),
                }
                .into());
            }

            if !is_known_metadata_tag(tag) {
                // Unknown out-of-line tags (MakerNotes, XMP, ICC, previews) are
                // never queried by `dng::parse`; omit them so we neither read
                // their bytes from disk nor break bounds checks in the compacted
                // TIFF buffer.
                continue;
            }

            check_metadata_budget(&mut metadata_budget_used, byte_len)?;
            let payload = read_exact_at(reader, file_len, value_offset, byte_len, "IFD value")?;
            kept_entries.push(CompactEntry {
                tag,
                field_type,
                count,
                value: CompactEntryValue::Bytes(payload),
            });
        }

        let scheduled = ifds.len() + queue.len() + 1 + usize::from(orig_next_ifd != 0);
        if scheduled > MAX_DIRECTORIES {
            return Err(DngError::DirectoryLimit {
                limit: MAX_DIRECTORIES,
            });
        }
        if let Some(sub_offsets) = sub_ifd_offsets_for_queue {
            for sub_offset in sub_offsets {
                queue.push_back((sub_offset, false, depth + 1));
            }
        }
        if orig_next_ifd != 0 {
            queue.push_back((orig_next_ifd, is_top_level, depth));
        }

        ifds.push(CompactIfd {
            orig_offset,
            entries: kept_entries,
            orig_next_ifd,
        });
    }

    // Two-pass serialization: compute compacted offsets first, then emit bytes.
    let mut cursor = variant.header_width();
    let mut ifd_offsets = Vec::with_capacity(ifds.len());
    for ifd in &ifds {
        ifd_offsets.push(cursor);
        let size = count_width
            .checked_add(
                ifd.entries
                    .len()
                    .checked_mul(entry_width)
                    .ok_or(DngError::ArithmeticOverflow("compacted IFD table"))?,
            )
            .and_then(|v| v.checked_add(next_ifd_width))
            .ok_or(DngError::ArithmeticOverflow("compacted IFD size"))?;
        cursor = cursor
            .checked_add(size)
            .ok_or(DngError::ArithmeticOverflow("compacted TIFF offset"))?;
    }

    let mut out_of_line_offsets: Vec<Vec<Option<usize>>> = Vec::with_capacity(ifds.len());
    for ifd in &ifds {
        let mut entry_offsets = Vec::with_capacity(ifd.entries.len());
        for entry in &ifd.entries {
            let payload_len = match &entry.value {
                CompactEntryValue::Bytes(bytes) => bytes.len(),
                CompactEntryValue::SubIfds(offsets) => offsets
                    .len()
                    .checked_mul(inline_width)
                    .ok_or(DngError::ArithmeticOverflow("compacted SubIFD byte length"))?,
            };
            if payload_len > inline_width {
                entry_offsets.push(Some(cursor));
                cursor = cursor
                    .checked_add(payload_len)
                    .ok_or(DngError::ArithmeticOverflow("compacted TIFF payload offset"))?;
            } else {
                entry_offsets.push(None);
            }
        }
        out_of_line_offsets.push(entry_offsets);
    }

    if cursor > MAX_METADATA_BYTES {
        return Err(DngError::MetadataLimit {
            actual: cursor,
            limit: MAX_METADATA_BYTES,
        });
    }

    let mut out = Vec::new();
    out.try_reserve_exact(cursor)
        .map_err(|_| DngError::AllocationFailed { elements: cursor })?;

    match byte_order {
        ByteOrder::Little => out.extend_from_slice(b"II"),
        ByteOrder::Big => out.extend_from_slice(b"MM"),
    }
    out.extend_from_slice(&byte_order.to_u16_bytes(header.magic));
    let first_compacted = ifd_offsets[0];
    match variant {
        Variant::Classic => {
            let first_u32 = u32::try_from(first_compacted)
                .map_err(|_| DngError::ArithmeticOverflow("classic first IFD offset"))?;
            out.extend_from_slice(&byte_order.to_u32_bytes(first_u32));
        }
        Variant::BigTiff => {
            out.extend_from_slice(&byte_order.to_u16_bytes(8));
            out.extend_from_slice(&byte_order.to_u16_bytes(0));
            out.extend_from_slice(&byte_order.to_u64_bytes(first_compacted as u64));
        }
    }

    let mut deferred_payloads: Vec<Vec<u8>> = Vec::new();
    for (ifd_idx, ifd) in ifds.iter().enumerate() {
        debug_assert_eq!(out.len(), ifd_offsets[ifd_idx]);
        match variant {
            Variant::Classic => {
                let count_u16 = u16::try_from(ifd.entries.len())
                    .map_err(|_| DngError::ArithmeticOverflow("classic IFD entry count"))?;
                out.extend_from_slice(&byte_order.to_u16_bytes(count_u16));
            }
            Variant::BigTiff => {
                out.extend_from_slice(&byte_order.to_u64_bytes(ifd.entries.len() as u64));
            }
        }

        for (entry_idx, entry) in ifd.entries.iter().enumerate() {
            out.extend_from_slice(&byte_order.to_u16_bytes(entry.tag));
            out.extend_from_slice(&byte_order.to_u16_bytes(entry.field_type.code()));
            match variant {
                Variant::Classic => {
                    let count_u32 = u32::try_from(entry.count)
                        .map_err(|_| DngError::ArithmeticOverflow("classic entry count"))?;
                    out.extend_from_slice(&byte_order.to_u32_bytes(count_u32));
                }
                Variant::BigTiff => {
                    out.extend_from_slice(&byte_order.to_u64_bytes(entry.count));
                }
            }

            let payload_bytes: Vec<u8> = match &entry.value {
                CompactEntryValue::Bytes(bytes) => bytes.clone(),
                CompactEntryValue::SubIfds(orig_children) => {
                    let mut buf = Vec::with_capacity(orig_children.len() * inline_width);
                    for &orig_child in orig_children {
                        let &child_idx = seen
                            .get(&orig_child)
                            .ok_or(DngError::DirectoryCycle { offset: orig_child })?;
                        let child_offset = ifd_offsets[child_idx];
                        match variant {
                            Variant::Classic => {
                                let off_u32 = u32::try_from(child_offset)
                                    .map_err(|_| DngError::ArithmeticOverflow("classic SubIFD offset"))?;
                                buf.extend_from_slice(&byte_order.to_u32_bytes(off_u32));
                            }
                            Variant::BigTiff => {
                                buf.extend_from_slice(&byte_order.to_u64_bytes(child_offset as u64));
                            }
                        }
                    }
                    buf
                }
            };

            if let Some(new_offset) = out_of_line_offsets[ifd_idx][entry_idx] {
                match variant {
                    Variant::Classic => {
                        let off_u32 = u32::try_from(new_offset)
                            .map_err(|_| DngError::ArithmeticOverflow("classic value offset"))?;
                        out.extend_from_slice(&byte_order.to_u32_bytes(off_u32));
                    }
                    Variant::BigTiff => {
                        out.extend_from_slice(&byte_order.to_u64_bytes(new_offset as u64));
                    }
                }
                deferred_payloads.push(payload_bytes);
            } else {
                out.extend_from_slice(&payload_bytes);
                let pad = inline_width - payload_bytes.len();
                out.resize(out.len() + pad, 0);
            }
        }

        let next_compacted = if ifd.orig_next_ifd == 0 {
            0
        } else {
            let &next_idx = seen.get(&ifd.orig_next_ifd).ok_or(DngError::DirectoryCycle {
                offset: ifd.orig_next_ifd,
            })?;
            ifd_offsets[next_idx]
        };
        match variant {
            Variant::Classic => {
                let next_u32 = u32::try_from(next_compacted)
                    .map_err(|_| DngError::ArithmeticOverflow("classic next IFD offset"))?;
                out.extend_from_slice(&byte_order.to_u32_bytes(next_u32));
            }
            Variant::BigTiff => {
                out.extend_from_slice(&byte_order.to_u64_bytes(next_compacted as u64));
            }
        }
        let _ = ifd.orig_offset;
    }

    for payload in deferred_payloads {
        out.extend_from_slice(&payload);
    }
    debug_assert_eq!(out.len(), cursor);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    use super::*;
    use crate::dng::{
        bench_support::{SegmentLayout, SyntheticCompression, build_segmented_dng},
        parse, parse_tile_plan_reader,
    };

    struct CountingReader<R> {
        inner: R,
        bytes_read: u64,
        seeks: usize,
    }

    impl<R> CountingReader<R> {
        fn new(inner: R) -> Self {
            Self {
                inner,
                bytes_read: 0,
                seeks: 0,
            }
        }
    }

    impl<R: Read> Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes_read += n as u64;
            Ok(n)
        }
    }

    impl<R: Seek> Seek for CountingReader<R> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks += 1;
            self.inner.seek(pos)
        }
    }

    #[test]
    fn seek_plan_reads_only_header_and_ifds_from_16_mib_dng() {
        let width = 4096_u32;
        let height = 2048_u32;
        let tile_w = 512_u32;
        let tile_h = 512_u32;
        let tile_count = (width / tile_w) * (height / tile_h);
        let tile_bytes = tile_w * tile_h * 2;
        let pixel_base = 4096_u32;
        let file_len = u64::from(pixel_base) + u64::from(tile_count) * u64::from(tile_bytes);
        assert!(file_len > 16 * 1024 * 1024);

        struct SparseDngReader {
            header: Vec<u8>,
            file_len: u64,
            pos: u64,
            bytes_read: u64,
        }
        impl Read for SparseDngReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let end = self.pos.saturating_add(buf.len() as u64);
                assert!(
                    end <= self.header.len() as u64,
                    "seek-based probe attempted to read pixel region at {}..{}",
                    self.pos,
                    end
                );
                let start = self.pos as usize;
                let slice = &self.header[start..start + buf.len()];
                buf.copy_from_slice(slice);
                self.pos = end;
                self.bytes_read += buf.len() as u64;
                Ok(buf.len())
            }
        }
        impl Seek for SparseDngReader {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                let next = match pos {
                    SeekFrom::Start(p) => p,
                    SeekFrom::Current(d) => self.pos.saturating_add_signed(d),
                    SeekFrom::End(d) => self.file_len.saturating_add_signed(d),
                };
                self.pos = next;
                Ok(self.pos)
            }
        }

        let mut header = vec![0_u8; pixel_base as usize];
        header[0..8].copy_from_slice(b"II*\0\x08\0\0\0");
        let model = b"Sparse 16MiB DNG\0";
        let model_off = 512_u32;
        header[model_off as usize..model_off as usize + model.len()].copy_from_slice(model);
        let tile_offs_off = 1024_u32;
        let tile_counts_off = 2048_u32;
        for i in 0..tile_count {
            let off = pixel_base + i * tile_bytes;
            let p = tile_offs_off as usize + (i as usize) * 4;
            header[p..p + 4].copy_from_slice(&off.to_le_bytes());
            let q = tile_counts_off as usize + (i as usize) * 4;
            header[q..q + 4].copy_from_slice(&tile_bytes.to_le_bytes());
        }
        let entries: Vec<(u16, u16, u32, [u8; 4])> = vec![
            (TAG_NEW_SUBFILE_TYPE, 4, 1, 0_u32.to_le_bytes()),
            (TAG_IMAGE_WIDTH, 4, 1, width.to_le_bytes()),
            (TAG_IMAGE_LENGTH, 4, 1, height.to_le_bytes()),
            (TAG_BITS_PER_SAMPLE, 3, 1, 16_u32.to_le_bytes()),
            (TAG_COMPRESSION, 3, 1, 1_u32.to_le_bytes()),
            (TAG_PHOTOMETRIC_INTERPRETATION, 3, 1, 32_803_u32.to_le_bytes()),
            (TAG_ORIENTATION, 3, 1, 1_u32.to_le_bytes()),
            (TAG_SAMPLES_PER_PIXEL, 3, 1, 1_u32.to_le_bytes()),
            (TAG_TILE_WIDTH, 4, 1, tile_w.to_le_bytes()),
            (TAG_TILE_LENGTH, 4, 1, tile_h.to_le_bytes()),
            (TAG_TILE_OFFSETS, 4, tile_count, tile_offs_off.to_le_bytes()),
            (TAG_TILE_BYTE_COUNTS, 4, tile_count, tile_counts_off.to_le_bytes()),
            (TAG_CFA_REPEAT_PATTERN_DIM, 3, 2, [2, 0, 2, 0]),
            (TAG_CFA_PATTERN, 1, 4, [0, 1, 1, 2]),
            (TAG_DNG_VERSION, 1, 4, [1, 4, 0, 0]),
            (
                TAG_UNIQUE_CAMERA_MODEL,
                2,
                model.len() as u32,
                model_off.to_le_bytes(),
            ),
        ];
        header[8..10].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        for (i, (tag, ty, count, raw)) in entries.iter().enumerate() {
            let at = 10 + i * 12;
            header[at..at + 2].copy_from_slice(&tag.to_le_bytes());
            header[at + 2..at + 4].copy_from_slice(&ty.to_le_bytes());
            header[at + 4..at + 8].copy_from_slice(&count.to_le_bytes());
            header[at + 8..at + 12].copy_from_slice(raw);
        }

        let mut reader = SparseDngReader {
            header,
            file_len,
            pos: 0,
            bytes_read: 0,
        };
        let plan = parse_tile_plan_reader(&mut reader, file_len).unwrap();
        assert_eq!(plan.width(), width);
        assert_eq!(plan.height(), height);
        assert_eq!(plan.segment_count(), tile_count as usize);
        assert!(
            reader.bytes_read < 16 * 1024,
            "expected < 16 KiB read for 16 MiB DNG, read {} bytes",
            reader.bytes_read
        );
        match plan.storage() {
            DngStoragePlan::Tiles {
                tile_width,
                tile_height,
                segments,
            } => {
                assert_eq!((*tile_width, *tile_height), (tile_w, tile_h));
                assert_eq!(segments[0].offset, u64::from(pixel_base));
                assert_eq!(segments[0].length, u64::from(tile_bytes));
            }
            other => panic!("expected tiled plan, got {other:?}"),
        }
    }

    #[test]
    fn seek_plan_matches_full_parse_on_tiled_and_stripped_dng() {
        let samples: Vec<u16> = (0..64 * 48).map(|i| ((i as u32 * 37) & 0x0fff) as u16).collect();
        for layout in [
            SegmentLayout::Tiles {
                tile_width: 16,
                tile_height: 16,
            },
            SegmentLayout::Strips { rows_per_strip: 12 },
        ] {
            let bytes = build_segmented_dng(64, 48, layout, SyntheticCompression::Uncompressed16, &samples);
            let full = parse(&bytes).unwrap();
            let mut reader = CountingReader::new(Cursor::new(&bytes));
            let plan = parse_tile_plan_reader(&mut reader, bytes.len() as u64).unwrap();
            assert_eq!(plan.width(), full.width);
            assert_eq!(plan.height(), full.height);
            assert_eq!(plan.sample_count(), full.sample_count);
            assert_eq!(plan.metadata, full.metadata);
            assert!(
                reader.bytes_read < bytes.len() as u64 / 2,
                "expected metadata read well below full file ({} vs {})",
                reader.bytes_read,
                bytes.len()
            );
        }
    }

    #[test]
    fn seek_plan_handles_sub_ifds_and_big_endian_big_tiff() {
        let mut bytes = vec![0_u8; 4096];
        bytes[0..2].copy_from_slice(b"MM");
        bytes[2..4].copy_from_slice(&43_u16.to_be_bytes());
        bytes[4..6].copy_from_slice(&8_u16.to_be_bytes());
        bytes[6..8].copy_from_slice(&0_u16.to_be_bytes());
        bytes[8..16].copy_from_slice(&16_u64.to_be_bytes());

        let raw_ifd_off = 512_u64;
        let model_off = 1536_u64;
        let model = b"BigTIFF Cam\0";
        bytes[model_off as usize..model_off as usize + model.len()].copy_from_slice(model);
        let pixel_off = 2048_u64;
        let pixel_len = 8_u64;

        let write_big_entry = |buf: &mut [u8], at: usize, tag: u16, ty: u16, count: u64, val: [u8; 8]| {
            buf[at..at + 2].copy_from_slice(&tag.to_be_bytes());
            buf[at + 2..at + 4].copy_from_slice(&ty.to_be_bytes());
            buf[at + 4..at + 12].copy_from_slice(&count.to_be_bytes());
            buf[at + 12..at + 20].copy_from_slice(&val);
        };

        bytes[16..24].copy_from_slice(&5_u64.to_be_bytes());
        write_big_entry(
            &mut bytes,
            24,
            TAG_NEW_SUBFILE_TYPE,
            4,
            1,
            [0, 0, 0, 1, 0, 0, 0, 0],
        );
        write_big_entry(&mut bytes, 44, TAG_ORIENTATION, 3, 1, [0, 1, 0, 0, 0, 0, 0, 0]);
        write_big_entry(&mut bytes, 64, TAG_SUB_IFDS, 18, 1, raw_ifd_off.to_be_bytes());
        write_big_entry(&mut bytes, 84, TAG_DNG_VERSION, 1, 4, [1, 4, 0, 0, 0, 0, 0, 0]);
        write_big_entry(
            &mut bytes,
            104,
            TAG_UNIQUE_CAMERA_MODEL,
            2,
            model.len() as u64,
            model_off.to_be_bytes(),
        );

        let raw_entries: Vec<(u16, u16, u64, [u8; 8])> = vec![
            (TAG_NEW_SUBFILE_TYPE, 4, 1, [0, 0, 0, 0, 0, 0, 0, 0]),
            (TAG_IMAGE_WIDTH, 4, 1, [0, 0, 0, 2, 0, 0, 0, 0]),
            (TAG_IMAGE_LENGTH, 4, 1, [0, 0, 0, 2, 0, 0, 0, 0]),
            (TAG_BITS_PER_SAMPLE, 3, 1, [0, 16, 0, 0, 0, 0, 0, 0]),
            (TAG_COMPRESSION, 3, 1, [0, 1, 0, 0, 0, 0, 0, 0]),
            (
                TAG_PHOTOMETRIC_INTERPRETATION,
                3,
                1,
                [0x80, 0x23, 0, 0, 0, 0, 0, 0],
            ),
            (TAG_STRIP_OFFSETS, 16, 1, pixel_off.to_be_bytes()),
            (TAG_SAMPLES_PER_PIXEL, 3, 1, [0, 1, 0, 0, 0, 0, 0, 0]),
            (TAG_ROWS_PER_STRIP, 4, 1, [0, 0, 0, 2, 0, 0, 0, 0]),
            (TAG_STRIP_BYTE_COUNTS, 16, 1, pixel_len.to_be_bytes()),
            (TAG_CFA_REPEAT_PATTERN_DIM, 3, 2, [0, 2, 0, 2, 0, 0, 0, 0]),
            (TAG_CFA_PATTERN, 1, 4, [0, 1, 1, 2, 0, 0, 0, 0]),
        ];
        bytes[512..520].copy_from_slice(&(raw_entries.len() as u64).to_be_bytes());
        for (i, &(tag, ty, count, val)) in raw_entries.iter().enumerate() {
            write_big_entry(&mut bytes, 520 + i * 20, tag, ty, count, val);
        }

        let full = parse(&bytes).unwrap();
        let mut reader = CountingReader::new(Cursor::new(&bytes));
        let plan = parse_tile_plan_reader(&mut reader, bytes.len() as u64).unwrap();
        assert_eq!(plan.width(), full.width);
        assert_eq!(plan.height(), full.height);
        assert_eq!(plan.metadata, full.metadata);
        assert_eq!(plan.storage().segments()[0].offset, pixel_off);
        assert_eq!(plan.storage().segments()[0].length, pixel_len);
    }

    fn crop_full_frame(full: &[u16], full_w: u32, region: rrrah_core::Rect) -> Vec<u16> {
        let fw = full_w as usize;
        let rx = region.x as usize;
        let ry = region.y as usize;
        let rw = region.width as usize;
        let rh = region.height as usize;
        let mut out = Vec::with_capacity(rw * rh);
        for row in 0..rh {
            let start = (ry + row) * fw + rx;
            out.extend_from_slice(&full[start..start + rw]);
        }
        out
    }

    #[test]
    fn viewport_decode_uncompressed_tiled_matches_full_decode_and_saves_io() {
        let (w, h, tw, th) = (128_u32, 96_u32, 16_u32, 16_u32);
        let samples: Vec<u16> = (0..(w * h) as usize)
            .map(|i| ((i as u32 * 257 + 13) & 0xffff) as u16)
            .collect();
        let bytes = build_segmented_dng(
            w,
            h,
            SegmentLayout::Tiles {
                tile_width: tw,
                tile_height: th,
            },
            SyntheticCompression::Uncompressed16,
            &samples,
        );
        let full = parse(&bytes).unwrap().decode_u16(&|| false).unwrap().pixels;

        let mut reader = CountingReader::new(Cursor::new(&bytes));
        let plan = parse_tile_plan_reader(&mut reader, bytes.len() as u64).unwrap();
        let full_pixel_bytes = u64::from(w) * u64::from(h) * 2;

        // Interior viewport crossing 2x2 tiles with halo=2 (still inside 2x2 tiles: [18..46) x [20..44)).
        let viewport = rrrah_core::Rect::new(20, 22, 24, 20);
        let mut seg_reader = CountingReader::new(Cursor::new(&bytes));
        let region = plan
            .decode_viewport(&mut seg_reader, viewport, 2, &|| false)
            .unwrap();
        assert_eq!(
            (region.x, region.y, region.width, region.height),
            (18, 20, 28, 24)
        );
        assert_eq!(region.segments_read, 4);
        assert_eq!(region.bytes_read, seg_reader.bytes_read);
        assert!(
            region.bytes_read < full_pixel_bytes / 4,
            "expected < 1/4 full pixel bytes ({} vs {})",
            region.bytes_read,
            full_pixel_bytes
        );
        let expected = crop_full_frame(&full, w, rrrah_core::Rect::new(18, 20, 28, 24));
        assert_eq!(region.pixels, expected);

        // Edge viewport clamped to image boundary.
        let edge_vp = rrrah_core::Rect::new(120, 88, 20, 20);
        let mut edge_reader = Cursor::new(&bytes);
        let edge = plan
            .decode_viewport(&mut edge_reader, edge_vp, 4, &|| false)
            .unwrap();
        assert_eq!((edge.x, edge.y, edge.width, edge.height), (116, 84, 12, 12));
        assert_eq!(edge.segments_read, 1);
        assert_eq!(
            edge.pixels,
            crop_full_frame(&full, w, rrrah_core::Rect::new(116, 84, 12, 12))
        );
    }

    #[test]
    fn viewport_decode_uncompressed_stripped_matches_full_decode_and_saves_io() {
        let (w, h, rps) = (128_u32, 128_u32, 8_u32);
        let samples: Vec<u16> = (0..(w * h) as usize)
            .map(|i| ((i as u32 * 97 + 7) & 0xffff) as u16)
            .collect();
        let bytes = build_segmented_dng(
            w,
            h,
            SegmentLayout::Strips { rows_per_strip: rps },
            SyntheticCompression::Uncompressed16,
            &samples,
        );
        let full = parse(&bytes).unwrap().decode_u16(&|| false).unwrap().pixels;

        let mut meta_reader = Cursor::new(&bytes);
        let plan = parse_tile_plan_reader(&mut meta_reader, bytes.len() as u64).unwrap();
        let full_pixel_bytes = u64::from(w) * u64::from(h) * 2;

        // Viewport spanning strips 2 and 3 (rows 16..32).
        let viewport = rrrah_core::Rect::new(10, 20, 40, 8);
        let mut seg_reader = CountingReader::new(Cursor::new(&bytes));
        let region = plan
            .decode_viewport(&mut seg_reader, viewport, 2, &|| false)
            .unwrap();
        assert_eq!((region.x, region.y, region.width, region.height), (8, 18, 44, 12));
        assert_eq!(region.segments_read, 2);
        assert_eq!(region.bytes_read, seg_reader.bytes_read);
        assert!(region.bytes_read < full_pixel_bytes / 4);
        assert_eq!(
            region.pixels,
            crop_full_frame(&full, w, rrrah_core::Rect::new(8, 18, 44, 12))
        );
    }

    #[test]
    fn viewport_decode_lossless_jpeg_tiled_matches_full_decode_and_saves_io() {
        let (w, h, tw, th) = (128_u32, 96_u32, 16_u32, 16_u32);
        let samples: Vec<u16> = (0..(w * h) as usize)
            .map(|i| ((i as u32 * 53 + (i as u32 / w) * 19) & 0x0fff) as u16)
            .collect();
        let bytes = build_segmented_dng(
            w,
            h,
            SegmentLayout::Tiles {
                tile_width: tw,
                tile_height: th,
            },
            SyntheticCompression::LosslessJpeg12,
            &samples,
        );
        let full = parse(&bytes).unwrap().decode_u16(&|| false).unwrap().pixels;

        let mut meta_reader = Cursor::new(&bytes);
        let plan = parse_tile_plan_reader(&mut meta_reader, bytes.len() as u64).unwrap();
        assert!(plan.is_lossless_jpeg());
        let full_compressed_bytes: u64 = plan.storage().segments().iter().map(|s| s.length).sum();

        let viewport = rrrah_core::Rect::new(34, 18, 26, 28);
        let mut seg_reader = CountingReader::new(Cursor::new(&bytes));
        let region = plan
            .decode_viewport(&mut seg_reader, viewport, 2, &|| false)
            .unwrap();
        assert_eq!(
            (region.x, region.y, region.width, region.height),
            (32, 16, 30, 32)
        );
        assert_eq!(region.segments_read, 4);
        assert_eq!(region.bytes_read, seg_reader.bytes_read);
        assert!(
            region.bytes_read < full_compressed_bytes / 4,
            "expected < 1/4 compressed bytes ({} vs {})",
            region.bytes_read,
            full_compressed_bytes
        );
        assert_eq!(
            region.pixels,
            crop_full_frame(&full, w, rrrah_core::Rect::new(32, 16, 30, 32))
        );
    }

    #[test]
    fn viewport_decode_applies_linearization_table_and_honors_cancellation() {
        // Minimal 32x32 8-bit tiled DNG (16x16 tiles, 4 tiles total) with a LinearizationTable.
        let (w, h, tw, th) = (32_u32, 32_u32, 16_u32, 16_u32);
        let tile_bytes = (tw * th) as usize;
        let model = b"LinTab DNG\0";
        let entry_count = 17_u16;
        let mut bytes = vec![0_u8; 8 + 2 + usize::from(entry_count) * 12 + 4];
        bytes[0..8].copy_from_slice(b"II*\0\x08\0\0\0");
        bytes[8..10].copy_from_slice(&entry_count.to_le_bytes());

        let model_off = bytes.len() as u32;
        bytes.extend_from_slice(model);
        let lut_off = bytes.len() as u32;
        for i in 0..256_u16 {
            bytes.extend_from_slice(&(i * 200 + 17).to_le_bytes());
        }
        let tile_offs_off = bytes.len() as u32;
        bytes.resize(bytes.len() + 16, 0);
        let tile_counts_off = bytes.len() as u32;
        for _ in 0..4 {
            bytes.extend_from_slice(&(tile_bytes as u32).to_le_bytes());
        }
        let mut tile_offs = Vec::new();
        for tile_idx in 0..4_u32 {
            tile_offs.push(bytes.len() as u32);
            for p in 0..tile_bytes {
                bytes.push(((tile_idx as usize * 53 + p) & 0xff) as u8);
            }
        }
        for (i, &off) in tile_offs.iter().enumerate() {
            let at = tile_offs_off as usize + i * 4;
            bytes[at..at + 4].copy_from_slice(&off.to_le_bytes());
        }
        let mut entries: Vec<(u16, u16, u32, [u8; 4])> = vec![
            (TAG_NEW_SUBFILE_TYPE, 4, 1, 0_u32.to_le_bytes()),
            (TAG_IMAGE_WIDTH, 4, 1, w.to_le_bytes()),
            (TAG_IMAGE_LENGTH, 4, 1, h.to_le_bytes()),
            (TAG_BITS_PER_SAMPLE, 3, 1, 8_u32.to_le_bytes()),
            (TAG_COMPRESSION, 3, 1, 1_u32.to_le_bytes()),
            (TAG_PHOTOMETRIC_INTERPRETATION, 3, 1, 32_803_u32.to_le_bytes()),
            (TAG_ORIENTATION, 3, 1, 1_u32.to_le_bytes()),
            (TAG_SAMPLES_PER_PIXEL, 3, 1, 1_u32.to_le_bytes()),
            (TAG_TILE_WIDTH, 4, 1, tw.to_le_bytes()),
            (TAG_TILE_LENGTH, 4, 1, th.to_le_bytes()),
            (TAG_TILE_OFFSETS, 4, 4, tile_offs_off.to_le_bytes()),
            (TAG_TILE_BYTE_COUNTS, 4, 4, tile_counts_off.to_le_bytes()),
            (TAG_CFA_REPEAT_PATTERN_DIM, 3, 2, [2, 0, 2, 0]),
            (TAG_CFA_PATTERN, 1, 4, [0, 1, 1, 2]),
            (TAG_DNG_VERSION, 1, 4, [1, 4, 0, 0]),
            (
                TAG_UNIQUE_CAMERA_MODEL,
                2,
                model.len() as u32,
                model_off.to_le_bytes(),
            ),
            (TAG_LINEARIZATION_TABLE, 3, 256, lut_off.to_le_bytes()),
        ];
        entries.sort_unstable_by_key(|e| e.0);
        for (i, (tag, ty, count, raw)) in entries.iter().enumerate() {
            let at = 10 + i * 12;
            bytes[at..at + 2].copy_from_slice(&tag.to_le_bytes());
            bytes[at + 2..at + 4].copy_from_slice(&ty.to_le_bytes());
            bytes[at + 4..at + 8].copy_from_slice(&count.to_le_bytes());
            bytes[at + 8..at + 12].copy_from_slice(raw);
        }

        let full = parse(&bytes).unwrap().decode_u16(&|| false).unwrap().pixels;
        let mut meta_reader = Cursor::new(&bytes);
        let plan = parse_tile_plan_reader(&mut meta_reader, bytes.len() as u64).unwrap();
        let mut seg_reader = CountingReader::new(Cursor::new(&bytes));
        let vp = rrrah_core::Rect::new(18, 2, 10, 10);
        let region = plan.decode_viewport(&mut seg_reader, vp, 1, &|| false).unwrap();
        assert_eq!(region.segments_read, 1);
        assert_eq!(
            region.pixels,
            crop_full_frame(&full, w, rrrah_core::Rect::new(17, 1, 12, 12))
        );

        let mut cancel_reader = CountingReader::new(Cursor::new(&bytes));
        let err = plan
            .decode_viewport(&mut cancel_reader, vp, 1, &|| true)
            .unwrap_err();
        assert!(matches!(err, DngError::Cancelled { .. }));
        assert_eq!(cancel_reader.bytes_read, 0);
    }
}
