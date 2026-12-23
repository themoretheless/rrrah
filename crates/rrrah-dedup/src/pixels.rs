//! Explicit sRGB, straight-alpha RGBA8 input for normalized pixel evidence.
//!
//! Transparent RGB is ignored for pixel equality. Perceptual fingerprints use
//! area-averaged linear-light luminance over both black and white backgrounds;
//! two backgrounds retain alpha information. Equal perceptual hashes are only
//! candidates. The decoder adapter must normalize orientation/color first.

/// Included in every pixel digest and future cache recipe.
pub const PIXEL_RECIPE_VERSION: u32 = 1;
const EDGE: usize = 9;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PixelError {
    #[error("invalid RGBA8 dimensions or byte count")]
    Layout,
    #[error("pixel count exceeds the supplied resource budget")]
    Budget,
    #[error("operation cancelled")]
    Cancelled,
}

#[derive(Debug, Clone, Copy)]
pub struct Rgba8View<'a> {
    width: u32,
    height: u32,
    bytes: &'a [u8],
}

/// Fingerprints for the eight square symmetries. Each entry contains row/column
/// dHash against black, then row/column dHash against white.
#[derive(Debug, Clone, PartialEq)]
pub struct Fingerprint {
    pub variants: [[u64; 4]; 8],
    pub mean_linear_rgb: [f64; 3],
    pub luminance_stddev: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comparison {
    pub distance: u32,
    /// Rotation/reflection variant of the right image (identity = 0).
    pub right_transform: usize,
    /// Both inputs have finite statistics and enough luminance variation for
    /// global hash evidence.
    /// This is an information check, not a calibrated duplicate decision.
    pub informative: bool,
}

impl Fingerprint {
    pub(crate) fn valid_statistics(&self) -> bool {
        self.mean_linear_rgb.iter().all(|value| value.is_finite())
            && self.luminance_stddev.is_finite()
            && self.luminance_stddev >= 0.0
    }

    pub(crate) fn is_informative(&self) -> bool {
        self.valid_statistics() && self.luminance_stddev > 0.001
    }

    /// Compare to the best transform. Always expose low-information inputs.
    /// A caller must qualify thresholds with positive and negative fixtures.
    pub fn compare(&self, other: &Self, allow_transforms: bool) -> Comparison {
        self.compare_with_informative(
            self.is_informative(),
            other,
            other.is_informative(),
            allow_transforms,
        )
    }

    #[inline]
    pub(crate) fn compare_with_informative(
        &self,
        self_informative: bool,
        other: &Self,
        other_informative: bool,
        allow_transforms: bool,
    ) -> Comparison {
        let count = if allow_transforms { 8 } else { 1 };
        let q0 = pack_u128_pair(&self.variants[0]);
        let mut min_distance = u32::MAX;
        let mut best_transform = 0;
        for (index, vi) in other.variants[..count].iter().enumerate() {
            let b = pack_u128_pair(vi);
            let distance = (q0[0] ^ b[0]).count_ones() + (q0[1] ^ b[1]).count_ones();
            if distance < min_distance {
                min_distance = distance;
                best_transform = index;
                if min_distance == 0 {
                    break;
                }
            }
        }
        Comparison {
            distance: if min_distance == u32::MAX { 0 } else { min_distance },
            right_transform: best_transform,
            informative: self_informative && other_informative,
        }
    }
}

#[inline(always)]
pub(crate) const fn pack_u128_pair(w: &[u64; 4]) -> [u128; 2] {
    [
        (w[0] as u128) | ((w[1] as u128) << 64),
        (w[2] as u128) | ((w[3] as u128) << 64),
    ]
}

impl<'a> Rgba8View<'a> {
    /// Validate layout before any read; storage is borrowed and never copied.
    ///
    /// # Errors
    /// Rejects empty/overflowing layout, wrong byte count, or budget overflow.
    pub fn new(width: u32, height: u32, bytes: &'a [u8], max_pixels: u64) -> Result<Self, PixelError> {
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or(PixelError::Layout)?;
        if width == 0 || height == 0 {
            return Err(PixelError::Layout);
        }
        if pixels > max_pixels {
            return Err(PixelError::Budget);
        }
        let length = pixels
            .checked_mul(4)
            .and_then(|size| usize::try_from(size).ok())
            .ok_or(PixelError::Layout)?;
        if length != bytes.len() {
            return Err(PixelError::Layout);
        }
        Ok(Self { width, height, bytes })
    }

    /// Digest canonical pixels with dimensions and recipe version. Only RGB
    /// under alpha zero is canonicalized; visible RGB and alpha remain exact.
    ///
    /// # Errors
    /// Returns cancellation without yielding a partial digest.
    pub fn pixel_digest(&self, cancel: impl Fn() -> bool) -> Result<[u8; 32], PixelError> {
        let mut hash = blake3::Hasher::new();
        hash.update(b"rrrah-normalized-srgb-rgba8");
        hash.update(&PIXEL_RECIPE_VERSION.to_le_bytes());
        hash.update(&self.width.to_le_bytes());
        hash.update(&self.height.to_le_bytes());
        let chunks = self.bytes.as_chunks::<4>().0;
        let mut buffer = [0_u8; 4096 * 4];
        for (chunk_idx, chunk) in chunks.chunks(4096).enumerate() {
            if cancel() {
                return Err(PixelError::Cancelled);
            }
            let byte_start = chunk_idx * 4096 * 4;
            let byte_end = byte_start + chunk.len() * 4;
            let has_transparent = chunk.iter().any(|p| p[3] == 0);
            if has_transparent {
                let mut buf_idx = 0;
                for pixel in chunk {
                    if pixel[3] == 0 {
                        buffer[buf_idx..buf_idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        buffer[buf_idx..buf_idx + 4].copy_from_slice(pixel);
                    }
                    buf_idx += 4;
                }
                hash.update(&buffer[..buf_idx]);
            } else {
                hash.update(&self.bytes[byte_start..byte_end]);
            }
        }
        if cancel() {
            return Err(PixelError::Cancelled);
        }
        Ok(*hash.finalize().as_bytes())
    }

    /// Byte-confirm normalized pixel equality, independently of digest equality.
    ///
    /// # Errors
    /// Returns cancellation rather than an equality claim.
    pub fn same_pixels(&self, other: &Self, cancel: impl Fn() -> bool) -> Result<bool, PixelError> {
        if cancel() {
            return Err(PixelError::Cancelled);
        }
        if self.width != other.width || self.height != other.height {
            return Ok(false);
        }
        // Keep fast byte comparison bounded so identical buffers still observe
        // cancellation between blocks and before an equality claim.
        for (left, right) in self.bytes.chunks(4096 * 4).zip(other.bytes.chunks(4096 * 4)) {
            if cancel() {
                return Err(PixelError::Cancelled);
            }
            if left == right {
                continue;
            }
            for (a, b) in left
                .as_chunks::<4>()
                .0
                .iter()
                .zip(right.as_chunks::<4>().0.iter())
            {
                if a[3] != b[3] || (a[3] != 0 && a[..3] != b[..3]) {
                    return Ok(false);
                }
            }
        }
        if cancel() {
            return Err(PixelError::Cancelled);
        }
        Ok(true)
    }

    /// Extract a bounded feature grid. Every source pixel contributes to its
    /// normalized footprint; large sources are not sparsely point-sampled.
    ///
    /// # Errors
    /// Returns cancellation at most 4096 source contributions after a request.
    pub fn fingerprint(&self, cancel: impl Fn() -> bool) -> Result<Fingerprint, PixelError> {
        let lut = srgb_u8_to_linear_lut();
        let pixels = self.bytes.as_chunks::<4>().0;
        fingerprint_from_linear(
            self.width,
            self.height,
            |idx| {
                let pixel = pixels[idx];
                [
                    lut[pixel[0] as usize],
                    lut[pixel[1] as usize],
                    lut[pixel[2] as usize],
                    f64::from(pixel[3]) / 255.0,
                ]
            },
            cancel,
        )
    }
}

fn srgb_u8_to_linear_lut() -> &'static [f64; 256] {
    static LUT: std::sync::OnceLock<[f64; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|i| linear(i as u8)))
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
pub(crate) fn fingerprint_from_linear(
    width: u32,
    height: u32,
    read_pixel: impl Fn(usize) -> [f64; 4],
    cancel: impl Fn() -> bool,
) -> Result<Fingerprint, PixelError> {
    if cancel() {
        return Err(PixelError::Cancelled);
    }
    let w_usize = usize::try_from(width).map_err(|_| PixelError::Layout)?;
    let mut black = [0.0; EDGE * EDGE];
    let mut white = [0.0; EDGE * EDGE];
    let mut mean_rgb = [0.0; 3];
    let mut contributions = 0_usize;
    let w_f = f64::from(width);
    let h_f = f64::from(height);
    let edge_f = EDGE as f64;
    for y in 0..EDGE {
        let top = y as f64 * h_f / edge_f;
        let bottom = (y + 1) as f64 * h_f / edge_f;
        let sy_start = top.floor() as u32;
        let sy_end = (bottom.ceil() as u32).min(height);
        for x in 0..EDGE {
            let left = x as f64 * w_f / edge_f;
            let right = (x + 1) as f64 * w_f / edge_f;
            let area = (right - left) * (bottom - top);
            let sx_start = left.floor() as u32;
            let sx_end = (right.ceil() as u32).min(width);
            let mut b_acc = 0.0;
            let mut w_acc = 0.0;
            let mut mr = 0.0;
            let mut mg = 0.0;
            let mut mb = 0.0;
            for sy in sy_start..sy_end {
                let wy = bottom.min(f64::from(sy + 1)) - top.max(f64::from(sy));
                let row_base = sy as usize * w_usize;
                for sx in sx_start..sx_end {
                    if contributions.is_multiple_of(4096) && cancel() {
                        return Err(PixelError::Cancelled);
                    }
                    contributions += 1;
                    let wx = right.min(f64::from(sx + 1)) - left.max(f64::from(sx));
                    let weight = wx * wy / area;
                    let [r, g, b, alpha] = read_pixel(row_base + sx as usize);
                    if alpha == 0.0 {
                        w_acc += weight;
                        continue;
                    }
                    let luminance = r * 0.2126 + g * 0.7152 + b * 0.0722;
                    if alpha == 1.0 {
                        let lw = luminance * weight;
                        b_acc += lw;
                        w_acc += lw;
                        mr += r * weight;
                        mg += g * weight;
                        mb += b * weight;
                    } else {
                        let aw = alpha * weight;
                        let lw = luminance * aw;
                        b_acc += lw;
                        w_acc += lw + (1.0 - alpha) * weight;
                        mr += r * aw;
                        mg += g * aw;
                        mb += b * aw;
                    }
                }
            }
            let cell = y * EDGE + x;
            black[cell] = b_acc;
            white[cell] = w_acc;
            mean_rgb[0] += mr;
            mean_rgb[1] += mg;
            mean_rgb[2] += mb;
        }
    }
    let inv_cells = 1.0 / (EDGE * EDGE) as f64;
    for ch in &mut mean_rgb {
        *ch *= inv_cells;
    }
    if cancel() {
        return Err(PixelError::Cancelled);
    }
    let mean = black.iter().sum::<f64>() / (EDGE * EDGE) as f64;
    let variance = black.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (EDGE * EDGE) as f64;
    let mut variants = [[0; 4]; 8];
    for (transform, hashes) in variants.iter_mut().enumerate() {
        let b = difference_hash(&black, transform);
        let w = difference_hash(&white, transform);
        *hashes = [b[0], b[1], w[0], w[1]];
    }
    Ok(Fingerprint {
        variants,
        mean_linear_rgb: mean_rgb,
        luminance_stddev: variance.sqrt(),
    })
}

fn linear(value: u8) -> f64 {
    let normalized = f64::from(value) / 255.0;
    if normalized <= 0.04045 {
        normalized / 12.92
    } else {
        ((normalized + 0.055) / 1.055).powf(2.4)
    }
}

fn transformed(grid: &[f64; EDGE * EDGE], x: usize, y: usize, transform: usize) -> f64 {
    let last = EDGE - 1;
    let (x, y) = match transform {
        0 => (x, y),
        1 => (y, last - x),
        2 => (last - x, last - y),
        3 => (last - y, x),
        4 => (last - x, y),
        5 => (y, x),
        6 => (x, last - y),
        7 => (last - y, last - x),
        _ => unreachable!(),
    };
    grid[y * EDGE + x]
}

fn difference_hash(grid: &[f64; EDGE * EDGE], transform: usize) -> [u64; 2] {
    let mut hashes = [0_u64; 2];
    for y in 0..8 {
        for x in 0..8 {
            let current = transformed(grid, x, y, transform);
            let bit = 1 << (y * 8 + x);
            if current < transformed(grid, x + 1, y, transform) {
                hashes[0] |= bit;
            }
            if current < transformed(grid, x, y + 1, transform) {
                hashes[1] |= bit;
            }
        }
    }
    hashes
}
