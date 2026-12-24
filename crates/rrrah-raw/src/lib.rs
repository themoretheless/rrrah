//! Native RAW decoding and domain adaptation.
//!
//! Includes clean-room Canon EOS R8 CR3, TIFF/DNG, CR2, CRW/CIFF, NEF/NRW, ARW/SR2/SRF,
//! ORF, PEF/PTX, RW2/RWL, RAF, MRW, ERF, KDC/DCR/DCS, SRW, 3FR/FFF, MOS, IIQ/EIP,
//! MEF, BAY, Optio S4, and GoPro GPR/VC-5 sensor decoders.
#![allow(
    clippy::pedantic,
    clippy::chunks_exact_to_as_chunks,
    clippy::collapsible_if,
    clippy::missing_errors_doc,
    clippy::cast_precision_loss,
    clippy::manual_is_multiple_of,
    clippy::manual_checked_ops,
    clippy::too_many_arguments,
    clippy::precedence,
    clippy::manual_contains,
    clippy::needless_range_loop,
    clippy::manual_range_patterns,
    clippy::excessive_precision,
    clippy::items_after_test_module,
    clippy::useless_conversion,
    clippy::bool_assert_comparison,
    clippy::drop_non_drop
)]

pub use rrrah_decode_common::{
    DecodeError, DecodeRequest, GenerationToken, RawDevelopmentRecipe, RlaAlphaMode, RlaColorSpace,
    RlaFloatByteOrder, RpfRasterInterpretation, bounded_io,
};
mod optio_s4;
pub use optio_s4::{
    OPTIO_S4_SENSOR_SIZE, OptioS4SensorError, read_optio_s4_sensor_with_budget, unpack_optio_s4_sensor,
};

mod bay;
pub use bay::{
    BayReadError, BaySensorError, BaySensorLayout, read_bay_image_sensor_with_budget,
    read_bay_sensor_with_budget, unpack_bay_sensor,
};

mod ciff;
mod crw;
mod crw_entropy;
pub use crw::{NativeCrwDecoder, decode_crw_10d, decode_crw_10d_with_tables};

mod eip;
pub use eip::{
    EipEntry, EipError, EipManifest, EipRaw, EipSensor, decode_eip_file_sensor, decode_eip_sensor,
    eip_file_sensor_recipe, inspect_eip, probe_eip_file_sensor, read_eip_raw, read_eip_raw_with_budget,
};

mod camtiff;
pub use camtiff::erf::{EpsonMakerMetadata, read_erf_maker_metadata};
pub use camtiff::{decode_mef_zd_sensor, decode_mef_zd_sensor_file};
mod mrw;
pub use mrw::{MrwLayout, NativeMrwDecoder};
mod cr3;
#[doc(hidden)]
pub mod dng;
mod dng_backend;
mod native_backend;
mod native_router;
pub mod sniff;
pub mod vc5;
mod worker;
pub use worker::{RawWorkerPolicy, SandboxedRawDecoder, serve_raw_worker_once};
pub mod x3f;
pub use x3f::{
    X3fCamf, X3fCamfEntry, X3fCamfMatrix, X3fColorTransform, X3fEntry, X3fError, X3fImageInfo, X3fInventory,
    X3fLegacyChannels, X3fLegacyHuffman, X3fNoiseCurve, X3fProperties, crop_x3f_channels, decode_x3f_legacy,
    decode_x3f_legacy_auto, inspect_x3f, linearize_x3f_highlights, linearize_x3f_highlights_from_camf,
    repair_x3f_bad_pixels, repair_x3f_bad_pixels_from_camf, rotate_x3f_linear, sharpen_x3f_red,
    smooth_x3f_black_rows, smooth_x3f_chroma, smooth_x3f_hues, smooth_x3f_hues_wide, transform_x3f_pixels,
    visit_x3f_camf, x3f_block_enabled, x3f_chroma_guide, x3f_color_transform_auto, x3f_illuminant_matrix,
    x3f_linear_output, x3f_linear_raster, x3f_neutral_response, x3f_noise_curves_auto, x3f_wb_correction,
};

pub mod raster {
    /// Maximum single raster / VC-5 scratch allocation when no explicit budget is supplied (512 MiB).
    pub const MAX_RASTER_BYTES: u64 = 512 * 1024 * 1024;
}

/// SHA-256 digest of the resolved workspace lockfile, shared by every native
/// backend's semantic recipe. Must stay in sync with
/// `scripts/native-cr3-semantic-lock.sha256`.
pub const WORKSPACE_LOCK_DIGEST: [u8; 32] = [
    0xf6, 0x83, 0x63, 0x8c, 0x01, 0x1b, 0x0a, 0xff, 0xc4, 0x41, 0x4a, 0x81, 0xd3, 0x6d, 0x93, 0x8d, 0x94,
    0x8e, 0xc0, 0xe1, 0xf0, 0xcf, 0x44, 0xb0, 0xf3, 0xce, 0x67, 0xc7, 0xab, 0xb0, 0xfe, 0x1a,
];

use std::{path::Path, time::Duration};

pub use dng::{DecodedTileRegion, DngStoragePlan, DngTilePlan, SegmentRange};
pub use dng_backend::{
    NATIVE_DNG_BACKEND_ID, NATIVE_DNG_MOSAIC_CONTRACT_1, NativeDngDecoder, RawMetadataProbe, plan_dng_file,
    plan_dng_reader, probe_dng_bytes, probe_dng_file, probe_dng_reader,
};
pub use native_backend::{
    NATIVE_CR3_BACKEND_ID, NATIVE_EOS_R8_MOSAIC_CONTRACT_1, NativeCr3Decoder, PreparedCr3,
};
pub use native_router::NativeRawDecoder;
use rrrah_core::{DecodedMosaic, MosaicRecipeManifest};

pub trait RawDecoder: Send + Sync {
    fn mosaic_recipe(&self, request: &DecodeRequest) -> Result<MosaicRecipeManifest, DecodeError>;
    fn decode(&self, request: &DecodeRequest) -> Result<DecodeOutput, DecodeError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AdaptTimings {
    pub layout_cfa: Duration,
    pub levels: Duration,
    pub color: Duration,
    pub geometry: Duration,
    pub finalize: Duration,
    pub total: Duration,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DecodeTimings {
    pub source_open: Duration,
    pub decoder_select: Duration,
    pub raw_image: Duration,
    /// Exactly `decoder_select + raw_image`.
    pub raw_decode: Duration,
    pub native: Option<NativeDecodeTimings>,
    pub dng: Option<DngDecodeTimings>,
    pub adapt: AdaptTimings,
    pub adapt_metadata: Duration,
    pub total: Duration,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DngDecodeTimings {
    pub tiff_header: Duration,
    pub ifd_walk: Duration,
    pub raw_ifd_select: Duration,
    pub metadata: Duration,
    pub storage_plan: Duration,
    pub pixel_unpack: Duration,
    pub linearization: Duration,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NativeDecodeTimings {
    pub plane_decode: [Duration; 4],
    pub plane_wall: Duration,
    pub interleave: Duration,
    pub worker_count: u8,
}

#[derive(Debug, Clone)]
pub struct DecodeOutput {
    pub mosaic: DecodedMosaic,
    pub timings: DecodeTimings,
}

pub fn decode_file(path: impl AsRef<Path>) -> Result<DecodeOutput, DecodeError> {
    NativeRawDecoder.decode(&DecodeRequest::new(path.as_ref()))
}

/// Extracts validated RAW metadata from `path` without allocating or decoding
/// the sensor mosaic buffer. DNG/GPR/TIFF files use seek-based metadata reads.
pub fn probe_raw_file(path: impl AsRef<Path>) -> Result<RawMetadataProbe, DecodeError> {
    NativeRawDecoder.probe(&DecodeRequest::new(path.as_ref()))
}

/// Retrieve development instructions independently of cached sensor samples.
pub fn raw_development_opcodes(
    request: &DecodeRequest,
) -> Result<rrrah_core::develop::OpcodeLists, DecodeError> {
    request.check_cancelled()?;
    if !request.path.extension().is_some_and(|e| {
        e.eq_ignore_ascii_case("dng")
            || e.eq_ignore_ascii_case("gpr")
            || e.eq_ignore_ascii_case("tif")
            || e.eq_ignore_ascii_case("tiff")
    }) {
        return Ok(rrrah_core::develop::OpcodeLists::default());
    }
    let data = bounded_io::read_managed(request)?;
    dng::opcode_lists(&data).map_err(DecodeError::NativeDng)
}

#[cfg(test)]
mod api_contract_regressions {
    use super::*;

    #[test]
    fn stale_request_is_rejected_without_io() {
        let mut request = DecodeRequest::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml/absent.cr3"),
        );
        request.cancellation = Some(GenerationToken::new(
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(2)),
            1,
        ));
        let budget = rrrah_core::MemoryBudget::new(1024);
        request.memory_budget = Some(budget.clone());
        assert!(matches!(
            NativeRawDecoder.decode(&request),
            Err(DecodeError::Cancelled)
        ));
        assert!(matches!(
            NativeRawDecoder.mosaic_recipe(&request),
            Err(DecodeError::Cancelled)
        ));
        assert_eq!((budget.used(), budget.peak()), (0, 0));
    }
}

#[cfg(test)]
mod opcode_geometry_serde_compatibility_tests {
    #[test]
    fn old_lists_remain_square_and_new_aspect_roundtrips() {
        use rrrah_core::develop::OpcodeLists;
        let old = r#"{"list1":[],"list2":[],"list3":[]}"#;
        let lists: OpcodeLists = serde_json::from_str(old).unwrap();
        assert_eq!(lists.pixel_aspect, None);
        assert_eq!(
            serde_json::to_value(&lists).unwrap(),
            serde_json::from_str::<serde_json::Value>(old).unwrap()
        );
        for aspect in [0.5, 1.0, 2.0] {
            let mut current = lists.clone();
            current.pixel_aspect = Some(aspect);
            let encoded = serde_json::to_string(&current).unwrap();
            assert_eq!(serde_json::from_str::<OpcodeLists>(&encoded).unwrap(), current);
        }
    }
}

#[cfg(test)]
mod gpr_opcode_tests {
    use super::*;

    #[test]
    #[ignore = "requires pinned official GoPro sample corpus via RRRAH_GPR_CORPUS"]
    fn official_gpr_corrections_are_not_silently_omitted() {
        use rrrah_core::develop::Opcode;
        let root = std::path::PathBuf::from(
            std::env::var_os("RRRAH_GPR_CORPUS").expect("official corpus directory"),
        );
        for name in ["HERO9", "Fusion-back", "Fusion-front"] {
            let budget = rrrah_core::MemoryBudget::new(32 * 1024 * 1024);
            let mut request = DecodeRequest::new(root.join(format!("{name}.GPR")));
            request.memory_budget = Some(budget.clone());
            let lists = raw_development_opcodes(&request).unwrap();
            assert!(lists.list1.is_empty());
            if name == "HERO9" {
                assert_eq!(lists.list2.len(), 4);
                assert!(lists.list2.iter().all(|op| matches!(op, Opcode::GainMap { .. })));
                assert!(lists.list3.is_empty());
            } else {
                assert!(lists.list2.is_empty());
                assert_eq!(lists.list3.len(), 1);
                assert!(matches!(lists.list3[0], Opcode::WarpRectilinear { .. }));
            }
            assert_eq!(budget.used(), 0);
        }
    }
}
