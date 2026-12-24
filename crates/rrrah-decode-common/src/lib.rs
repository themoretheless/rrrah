//! Shared decoder request types, cancellation tokens, bounded I/O, sample
//! conversion, and optional PNG color/ICC helpers.
//!
//! This leaf crate prevents non-RAW decoder crates from depending on
//! `rrrah-raw`, `rrrah-scientific`, or `rrrah-vector`.
#![allow(
    clippy::missing_errors_doc,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

pub mod bounded_io;
#[cfg(feature = "png-color")]
pub mod icc_colorimetry;
#[cfg(feature = "png-color")]
pub mod png_color;
pub mod sample;

#[cfg(feature = "png-color")]
pub use png_color::PngColorError;

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use rrrah_core::FrameError;
use thiserror::Error;

/// Conservative state/history heap credit for the pinned zlib-rs 0.6.8 backend.
/// The texture crate allocator probe verifies the bound on each tested target.
pub const DEFLATE_DECODER_CREDIT_BYTES: u64 = 65536;

/// Maximum single raster / VC-5 scratch allocation when no explicit budget is supplied (512 MiB).
pub const MAX_RASTER_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RlaAlphaMode {
    Straight,
    Premultiplied,
}

/// Explicit producer color interpretation; float storage alone does not declare linear light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RlaColorSpace {
    Srgb,
    LinearSrgb,
}

/// Float RLA records have producer-dependent byte order; never infer it from values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RlaFloatByteOrder {
    Little,
    Big,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RpfRasterInterpretation {
    pub rgb: [u16; 3],
    pub matte: Option<u16>,
    pub alpha_mode: RlaAlphaMode,
    pub color_space: rrrah_core::RasterColorSpace,
}

/// Explicit recipe for consumers developing a full sensor frame.
/// Sensor extraction itself remains unchanged; default development is preserved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RawDevelopmentRecipe {
    #[default]
    NativeDefault,
    Bilinear,
}

#[derive(Debug, Clone)]
pub struct DecodeRequest {
    pub path: PathBuf,
    pub image_index: usize,
    /// Selected-frame RAW development recipe; distinct recipes require distinct cache identities.
    pub raw_development_recipe: RawDevelopmentRecipe,
    /// Explicit RPF channel, alpha and color interpretation. No inferred defaults.
    pub rpf_interpretation: Option<RpfRasterInterpretation>,
    /// Explicit producer-declared alpha association for RLA. None refuses
    /// alpha-bearing RLA; color interpretation remains a separate policy.
    pub rla_alpha_mode: Option<RlaAlphaMode>,
    /// Explicit byte order of producer-native float RLA records. None refuses float input.
    pub rla_float_byte_order: Option<RlaFloatByteOrder>,
    /// Explicit producer color interpretation for RLA, independent of alpha/storage.
    pub rla_color_space: Option<RlaColorSpace>,
    /// Explicit reference-white luminance for PQ BT.2020 conversion.
    pub pq_reference_white_nits: Option<f32>,
    /// HLG zero-black display: reference white, peak luminance, system gamma.
    pub hlg_display: Option<(f32, f32, f32)>,
    /// Explicit conventional interpretation for untagged TIFF, PNM, TGA and RLA.
    /// Defaults to false. Embedded ICC and declared color metadata take priority;
    /// unspecified linear/HDR primaries are never overridden by this setting.
    pub assume_untagged_srgb: bool,
    /// Explicit sRGB primaries/white point for samples already declared linear
    /// but lacking primaries (e.g. PFM). Defaults to false; tagged color/ICC and
    /// unspecified integer samples are never overridden. Unprofiled float TIFF
    /// may explicitly use linear sRGB. Does not apply a transfer curve.
    pub assume_untagged_linear_srgb: bool,
    /// Explicit Adobe-style PFM storage order. Default is bottom-up.
    pub pfm_top_down: bool,
    /// Explicit RGB primary/white xy coordinates for PNG gAMA without cHRM.
    /// None keeps the strict unknown-primary policy. Embedded color metadata
    /// takes priority; the gamma curve is retained rather than assumed sRGB.
    pub png_assumed_rgb_primaries: Option<[f64; 8]>,
    pub cancellation: Option<GenerationToken>,
    /// Optional admission for supported native decoder output allocations.
    pub memory_budget: Option<rrrah_core::MemoryBudget>,
}

impl DecodeRequest {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            image_index: 0,
            raw_development_recipe: RawDevelopmentRecipe::NativeDefault,
            rpf_interpretation: None,
            rla_alpha_mode: None,
            rla_float_byte_order: None,
            rla_color_space: None,
            pq_reference_white_nits: None,
            hlg_display: None,
            assume_untagged_srgb: false,
            assume_untagged_linear_srgb: false,
            pfm_top_down: false,
            png_assumed_rgb_primaries: None,
            cancellation: None,
            memory_budget: None,
        }
    }

    pub fn qualify_linear_color(&self, color: rrrah_core::RasterColorSpace) -> rrrah_core::RasterColorSpace {
        if self.assume_untagged_linear_srgb && color == rrrah_core::RasterColorSpace::LinearRgbUnspecified {
            rrrah_core::RasterColorSpace::LinearSrgb
        } else {
            color
        }
    }

    pub fn check_cancelled(&self) -> Result<(), DecodeError> {
        if self
            .cancellation
            .as_ref()
            .is_some_and(GenerationToken::is_cancelled)
        {
            Err(DecodeError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone)]
pub struct GenerationToken {
    generation: Arc<AtomicU64>,
    expected: u64,
    additional: Arc<[(Arc<AtomicU64>, u64)]>,
}

impl GenerationToken {
    pub fn new(generation: Arc<AtomicU64>, expected: u64) -> Self {
        Self {
            generation,
            expected,
            additional: Arc::from([]),
        }
    }

    /// Cancellation from either owner terminates the shared operation. Flattened
    /// conditions avoid recursive token traversal and deduplicate identical owners.
    #[must_use]
    pub fn combine(&self, other: &Self) -> Self {
        let mut additional = self.additional.to_vec();
        for condition in std::iter::once((&other.generation, other.expected)).chain(
            other
                .additional
                .iter()
                .map(|(owner, expected)| (owner, *expected)),
        ) {
            if Arc::ptr_eq(&self.generation, condition.0) && self.expected == condition.1 {
                continue;
            }
            if !additional
                .iter()
                .any(|(owner, expected)| Arc::ptr_eq(owner, condition.0) && *expected == condition.1)
            {
                additional.push((Arc::clone(condition.0), condition.1));
            }
        }
        Self {
            generation: Arc::clone(&self.generation),
            expected: self.expected,
            additional: additional.into(),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.generation.load(Ordering::Acquire) != self.expected
            || self
                .additional
                .iter()
                .any(|(owner, expected)| owner.load(Ordering::Acquire) != *expected)
    }
}

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error(transparent)]
    Memory(#[from] rrrah_core::BufferError),
    #[error("failed to open RAW source {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("RAW source {path} has {actual} bytes, above the native decoder limit of {limit}")]
    InputTooLarge { path: PathBuf, actual: u64, limit: u64 },
    #[error("could not allocate {bytes} bytes for the bounded RAW input")]
    InputAllocation { bytes: usize },
    #[error("native EOS R8 CR3 decoder failed: {0}")]
    NativeCr3(String),
    #[error("native DNG decoder failed: {0}")]
    NativeDng(String),
    #[error("native {format} decoder failed: {message}")]
    NativeCamera { format: &'static str, message: String },
    #[error(
        "unsupported RAW format for {path}; expected .cr3, .cr2, .nef, .nrw, .arw, .orf, .pef, .rw2, .raf, .dng, .tif, or .tiff"
    )]
    UnsupportedFormat { path: PathBuf },
    #[error("image index {index} is unsupported for this source")]
    UnsupportedImageIndex { index: usize },
    #[error("RAW decoder panicked; decode untrusted files in a sandboxed worker")]
    DecoderPanicked,
    #[error("decode was superseded by a newer open request")]
    Cancelled,
    #[error("RAW dimensions do not fit the domain representation")]
    DimensionOverflow,
    #[error("decoded frame is invalid: {0}")]
    InvalidFrame(#[from] FrameError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_token_cancels_stale_work() {
        let owner = Arc::new(AtomicU64::new(7));
        let token = GenerationToken::new(owner.clone(), 7);
        assert!(!token.is_cancelled());
        owner.store(8, Ordering::Release);
        assert!(token.is_cancelled());
        assert!(!GenerationToken::new(owner, 8).is_cancelled());
    }

    #[test]
    fn combined_generation_tokens_cancel_from_either_owner_and_deduplicate() {
        for cancelled_owner in 0..2 {
            let owners = [Arc::new(AtomicU64::new(4)), Arc::new(AtomicU64::new(9))];
            let first = GenerationToken::new(owners[0].clone(), 4);
            let second = GenerationToken::new(owners[1].clone(), 9);
            let combined = first.combine(&second).combine(&first).combine(&second);
            assert_eq!(combined.additional.len(), 1);
            assert!(!combined.is_cancelled());
            owners[cancelled_owner].fetch_add(1, Ordering::AcqRel);
            assert!(combined.is_cancelled());
        }
        let owner = Arc::new(AtomicU64::new(4));
        let token = GenerationToken::new(owner.clone(), 4);
        assert!(token.combine(&GenerationToken::new(owner, 5)).is_cancelled());
    }

    #[test]
    fn explicit_linear_assumption_only_qualifies_unspecified_linear_primaries() {
        use rrrah_core::RasterColorSpace as Color;
        let mut request = DecodeRequest::new("unused.pfm");
        assert_eq!(
            request.qualify_linear_color(Color::LinearRgbUnspecified),
            Color::LinearRgbUnspecified
        );
        request.assume_untagged_srgb = true;
        assert_eq!(
            request.qualify_linear_color(Color::LinearRgbUnspecified),
            Color::LinearRgbUnspecified
        );
        request.assume_untagged_linear_srgb = true;
        assert_eq!(
            request.qualify_linear_color(Color::LinearRgbUnspecified),
            Color::LinearSrgb
        );
        for color in [Color::Srgb, Color::LinearSrgb] {
            assert_eq!(request.qualify_linear_color(color.clone()), color);
        }
    }
}
