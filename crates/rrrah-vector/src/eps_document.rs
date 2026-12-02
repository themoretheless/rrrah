//! Explicit experimental native EPS document rasterization.
use crate::*;
use rrrah_core::{DecodedRaster, MemoryBudget, RasterColorSpace, RasterError, RasterPixels};
#[derive(Debug, Clone, Copy)]
pub struct EpsDocumentLimits {
    pub max_source_bytes: usize,
    pub compile: EpsCompileLimits,
    pub vm: EpsVmLimits,
    pub graphics: EpsGraphicsLimits,
    pub raster: EpsRasterLimits,
}
impl Default for EpsDocumentLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 64 * 1024 * 1024,
            compile: EpsCompileLimits::default(),
            vm: EpsVmLimits::default(),
            graphics: EpsGraphicsLimits::default(),
            raster: EpsRasterLimits::default(),
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub enum EpsDocumentError {
    #[error(transparent)]
    File(#[from] DecodeError),
    #[error("invalid EPS density or excessive raster dimensions")]
    Dimensions,
    #[error("EPS document rasterization cancelled")]
    Cancelled,
    #[error(transparent)]
    Source(#[from] EpsInspectError),
    #[error(transparent)]
    Bounds(#[from] EpsBoundsError),
    #[error(transparent)]
    Compile(#[from] EpsCompileError),
    #[error(transparent)]
    Vm(#[from] EpsVmError),
    #[error(transparent)]
    Render(#[from] EpsRasterError),
    #[error(transparent)]
    Raster(#[from] RasterError),
}
impl EpsDocumentError {
    /// Retains typed root-admission failures for foreground cache reclamation.
    pub fn memory_error(&self) -> Option<&rrrah_core::BufferError> {
        match self {
            Self::File(DecodeError::Memory(e))
            | Self::Compile(EpsCompileError::Memory(e))
            | Self::Vm(EpsVmError::Memory(e))
            | Self::Vm(EpsVmError::Graphics(EpsGraphicsError::Memory(e)))
            | Self::Raster(RasterError::Memory(e)) => Some(e),
            Self::Render(error) => match error {
                EpsRasterError::Memory(e)
                | EpsRasterError::Graphics(EpsGraphicsError::Memory(e))
                | EpsRasterError::Flatten(EpsFlattenError::Memory(e))
                | EpsRasterError::Fill(EpsFillError::Memory(e))
                | EpsRasterError::StrokeOutline(EpsStrokeError::Memory(e))
                | EpsRasterError::StrokePreparation(EpsStrokePrepareError::Graphics(
                    EpsGraphicsError::Memory(e),
                ))
                | EpsRasterError::StrokePreparation(EpsStrokePrepareError::Flatten(
                    EpsFlattenError::Memory(e),
                ))
                | EpsRasterError::StrokePreparation(EpsStrokePrepareError::Stroke(EpsStrokeError::Memory(
                    e,
                ))) => Some(e),
                _ => None,
            },
            _ => None,
        }
    }
}
/// Pixels per PostScript point, with transparent backdrop and explicit device
/// color policy. Source bytes belong to the caller; every native heap working
/// buffer and output uses `budget`. Unsupported operators refuse the document.
/// Embedded previews are never substituted for the original artwork.
pub fn decode_eps_document<F: FnMut() -> bool>(
    bytes: &[u8],
    pixels_per_point: f64,
    policy: EpsRasterColorPolicy,
    limits: EpsDocumentLimits,
    budget: &MemoryBudget,
    mut cancelled: F,
) -> Result<DecodedRaster, EpsDocumentError> {
    let prepared = prepare_eps_document(bytes, pixels_per_point, limits, budget, &mut cancelled)?;
    render_eps_document(prepared, policy, limits, budget, &mut cancelled)
}
struct PreparedEpsDocument {
    scene: EpsVectorScene,
    width: u32,
    height: u32,
    viewport: [f64; 6],
}
fn prepare_eps_document<F: FnMut() -> bool>(
    bytes: &[u8],
    pixels_per_point: f64,
    limits: EpsDocumentLimits,
    budget: &MemoryBudget,
    mut cancelled: F,
) -> Result<PreparedEpsDocument, EpsDocumentError> {
    if cancelled() {
        return Err(EpsDocumentError::Cancelled);
    }
    if !pixels_per_point.is_finite() || pixels_per_point <= 0. {
        return Err(EpsDocumentError::Dimensions);
    }
    let source = inspect_eps_source(bytes, limits.max_source_bytes)?;
    let bounds = inspect_eps_bounds(&source, &mut cancelled)?;
    let dimension = |axis: usize| {
        let size = ((bounds.maximum[axis] - bounds.minimum[axis]) * pixels_per_point).ceil();
        if !size.is_finite() || size < 1. || size > f64::from(u32::MAX) {
            Err(EpsDocumentError::Dimensions)
        } else {
            Ok(size as u32)
        }
    };
    let width = dimension(0)?;
    let height = dimension(1)?;
    if u64::from(width) * u64::from(height) > limits.raster.fill.max_pixels as u64 {
        return Err(EpsDocumentError::Dimensions);
    }
    let viewport = [
        pixels_per_point,
        0.,
        0.,
        -pixels_per_point,
        -bounds.minimum[0] * pixels_per_point,
        bounds.maximum[1] * pixels_per_point,
    ];
    if !viewport.iter().all(|v| v.is_finite()) {
        return Err(EpsDocumentError::Dimensions);
    }
    let program = compile_eps_program(&source, limits.compile, budget, &mut cancelled)?;
    let EpsVectorExecution { evaluation, scene } = crate::eps_vm::evaluate_eps_device_import_vectors(
        &program,
        limits.vm,
        limits.graphics,
        budget,
        &mut cancelled,
        crate::eps_graphics::EpsDeviceContext::new(viewport, width, height)
            .map_err(crate::EpsVmError::Graphics)?,
    )?;
    drop(evaluation);
    drop(program);
    Ok(PreparedEpsDocument {
        scene,
        width,
        height,
        viewport,
    })
}
fn render_eps_document<F: FnMut() -> bool>(
    prepared: PreparedEpsDocument,
    policy: EpsRasterColorPolicy,
    limits: EpsDocumentLimits,
    budget: &MemoryBudget,
    mut cancelled: F,
) -> Result<DecodedRaster, EpsDocumentError> {
    let PreparedEpsDocument {
        scene,
        width,
        height,
        viewport,
    } = prepared;
    let pixels = rasterize_eps_scene(
        &scene,
        width,
        height,
        viewport,
        policy,
        limits.raster,
        budget,
        &mut cancelled,
    )?;
    drop(scene);
    if cancelled() {
        return Err(EpsDocumentError::Cancelled);
    }
    Ok(DecodedRaster::new(
        width,
        height,
        RasterPixels::Rgba8(pixels.into()),
        RasterColorSpace::Srgb,
    )?)
}
/// Bounded file entry: source and output share root admission. Nonzero image
/// selection is refused and request cancellation is honored throughout.
pub fn decode_eps_file_document(
    request: &DecodeRequest,
    pixels_per_point: f64,
    policy: EpsRasterColorPolicy,
    limits: EpsDocumentLimits,
    budget: &MemoryBudget,
) -> Result<DecodedRaster, EpsDocumentError> {
    request.check_cancelled()?;
    if request.image_index != 0 {
        return Err(DecodeError::UnsupportedImageIndex {
            index: request.image_index,
        }
        .into());
    }
    let source = crate::bounded_io::read_managed_capped(request, budget, limits.max_source_bytes as u64)?;
    let mut cancelled = || {
        request
            .cancellation
            .as_ref()
            .is_some_and(GenerationToken::is_cancelled)
    };
    let prepared = prepare_eps_document(&source, pixels_per_point, limits, budget, &mut cancelled)?;
    drop(source);
    let raster = render_eps_document(prepared, policy, limits, budget, &mut cancelled)?;
    request.check_cancelled()?;
    Ok(raster)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn curved_and_self_intersecting_clippath_match_direct_clip_membership() {
        let clips = [
            "2 2 moveto 2 14 14 14 14 2 curveto closepath clip",
            "8 8 6 0 360 arc clip newpath 11 8 5 0 360 arc clip",
            "2 2 moveto 2 14 14 14 14 2 curveto closepath clip 0 4 16 7 rectclip",
            "1 1 moveto 15 14 lineto 2 13 lineto 14 2 lineto closepath eoclip",
            "1 1 moveto 15 14 lineto 2 13 lineto 14 2 lineto closepath clip 2 2 12 12 rectclip",
            "2 2 moveto 14 2 lineto 14 14 lineto 2 14 lineto closepath 5 5 moveto 11 5 lineto 11 11 lineto 5 11 lineto closepath eoclip",
        ];
        for density in [1., 2.] {
            for clip in clips {
                let root = MemoryBudget::new(32 * 1024 * 1024);
                let mut outputs = Vec::new();
                for draw in ["0 0 16 16 rectfill", "clippath initclip fill"] {
                    let source = format!(
                        "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 16 16\n%%EndComments\n1 setgray 0 0 16 16 rectfill 0 1 0 setrgbcolor {clip} {draw}\n%%EOF\n"
                    );
                    outputs.push(
                        decode_eps_document(
                            source.as_bytes(),
                            density,
                            EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                            EpsDocumentLimits::default(),
                            &root,
                            || false,
                        )
                        .unwrap(),
                    );
                }
                let (RasterPixels::Rgba8(a), RasterPixels::Rgba8(b)) =
                    (outputs[0].pixels(), outputs[1].pixels())
                else {
                    panic!()
                };
                assert_eq!(&a[..], &b[..], "density={density}: {clip}");
                drop(outputs);
                assert_eq!(root.used(), 0);
            }
        }
    }
    #[test]
    fn clippath_pixels_match_reference_and_zero_area_is_empty() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/eps/clippath-ghostscript-reference.json"
        ))
        .unwrap();
        assert_eq!(reference["pixel_cases"].as_array().unwrap().len(), 16);
        let mut matched = 0;
        for case in reference["pixel_cases"].as_array().unwrap() {
            let source = format!(
                "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 8 8\n%%EndComments\n1 setgray 0 0 8 8 rectfill 0 1 0 setrgbcolor\n{}\n%%EOF\n",
                case["source"].as_str().unwrap()
            );
            let root = MemoryBudget::new(32 * 1024 * 1024);
            let raster = decode_eps_document(
                source.as_bytes(),
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                EpsDocumentLimits::default(),
                &root,
                || false,
            )
            .unwrap();
            let RasterPixels::Rgba8(pixels) = raster.pixels() else {
                panic!()
            };
            let expected = &reference["pixel_rgb_by_sha256"][case["rgb_sha256"].as_str().unwrap()];
            let expected: Vec<u8> = expected
                .as_array()
                .unwrap()
                .chunks_exact(3)
                .flat_map(|p| {
                    [
                        p[0].as_u64().unwrap() as u8,
                        p[1].as_u64().unwrap() as u8,
                        p[2].as_u64().unwrap() as u8,
                        255,
                    ]
                })
                .collect();
            if case["scope"] == "zero-area raster boundary diagnostic" {
                // GS expands a retraced diagonal to device boundary pixels.
                // The native vector intersection has zero area; preserve that
                // invariant and record the rasterizer difference explicitly.
                assert!(pixels.iter().all(|&p| p == 255));
                assert_ne!(&pixels[..], &expected[..]);
            } else {
                assert_eq!(&pixels[..], &expected[..], "{}", case["name"]);
                matched += 1;
            }
            drop(raster);
            assert_eq!(root.used(), 0);
        }
        assert_eq!(matched, 15);
    }
    #[test]
    fn flatness_import_job_pixels_match_independent_reference() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/eps/flat-ghostscript-reference.json"
        ))
        .unwrap();
        let cases = reference["pixel_cases"].as_array().unwrap();
        assert_eq!(cases.len(), 8);
        let expected: Vec<u8> = reference["pixel_rgb"]
            .as_array()
            .unwrap()
            .chunks_exact(3)
            .flat_map(|p| {
                [
                    p[0].as_u64().unwrap() as u8,
                    p[1].as_u64().unwrap() as u8,
                    p[2].as_u64().unwrap() as u8,
                    255,
                ]
            })
            .collect();
        for case in cases {
            let root = MemoryBudget::new(32 * 1024 * 1024);
            let source = format!(
                "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 8 8\n%%EndComments\n1 setgray 0 0 8 8 rectfill 0 setgray\n{}\n%%EOF\n",
                case["source"].as_str().unwrap()
            );
            let raster = decode_eps_document(
                source.as_bytes(),
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                EpsDocumentLimits::default(),
                &root,
                || false,
            )
            .unwrap();
            let RasterPixels::Rgba8(pixels) = raster.pixels() else {
                panic!()
            };
            assert_eq!(&pixels[..], &expected[..], "{}", case["name"]);
            drop(raster);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn file_source_is_released_before_pixel_admission() {
        let mut code = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 512 512\n%%EndComments\n1 0 0 setrgbcolor 0 0 512 512 rectfill\n".to_vec();
        for _ in 0..4096 {
            code.extend_from_slice(b"% source padding with no paint or retained program objects........\n");
        }
        let path = std::env::temp_dir().join(format!("rrrah-eps-stage-{}.eps", std::process::id()));
        std::fs::write(&path, &code).unwrap();
        let policy = EpsRasterColorPolicy::DeviceGrayRgbAsSrgb;
        let generous = MemoryBudget::new(8 * 1024 * 1024);
        let reference = decode_eps_document(&code, 1., policy, limits(), &generous, || false).unwrap();
        let peak = generous.peak();
        let RasterPixels::Rgba8(expected) = reference.pixels() else {
            panic!()
        };
        assert!(expected.chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
        let tight = MemoryBudget::new(peak);
        let output =
            decode_eps_file_document(&DecodeRequest::new(&path), 1., policy, limits(), &tight).unwrap();
        let RasterPixels::Rgba8(actual) = output.pixels() else {
            panic!()
        };
        assert_eq!(&actual[..], &expected[..]);
        assert_eq!(tight.used(), 512 * 512 * 4);
        assert!(tight.peak() <= peak);
        drop(output);
        drop(reference);
        assert_eq!((tight.used(), generous.used()), (0, 0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn staged_file_every_budget_refusal_releases_credit_and_retries() {
        let path = std::env::temp_dir().join(format!("rrrah-eps-budget-{}.eps", std::process::id()));
        std::fs::write(&path, CODE).unwrap();
        let request = DecodeRequest::new(&path);
        let policy = EpsRasterColorPolicy::DeviceGrayRgbAsSrgb;
        let root = MemoryBudget::new(100_000);
        let reference = decode_eps_file_document(&request, 1., policy, limits(), &root).unwrap();
        let peak = root.peak();
        let RasterPixels::Rgba8(expected) = reference.pixels() else {
            panic!()
        };
        let mut refusals = 0;
        for limit in 0..=peak {
            let budget = MemoryBudget::new(limit);
            match decode_eps_file_document(&request, 1., policy, limits(), &budget) {
                Ok(output) => {
                    let RasterPixels::Rgba8(actual) = output.pixels() else {
                        panic!()
                    };
                    assert_eq!(&actual[..], &expected[..]);
                    assert_eq!(budget.used(), 64);
                }
                Err(error) => {
                    assert!(error.memory_error().is_some(), "limit={limit}: {error:?}");
                    refusals += 1;
                }
            }
            assert_eq!(budget.used(), 0, "limit={limit}");
            assert!(budget.peak() <= limit);
        }
        assert!(refusals > 0);
        let retried = decode_eps_file_document(&request, 1., policy, limits(), &root).unwrap();
        let RasterPixels::Rgba8(actual) = retried.pixels() else {
            panic!()
        };
        assert_eq!(&actual[..], &expected[..]);
        drop(retried);
        drop(reference);
        assert_eq!(root.used(), 0);
        std::fs::remove_file(path).unwrap();
        eprintln!(
            "EPS staged file: {} byte-exact budgets, {refusals} typed refusals, exact retry, final root=0",
            peak + 1
        );
    }

    #[test]
    fn staged_document_every_cancellation_checkpoint_releases_credit_and_retries() {
        let policy = EpsRasterColorPolicy::DeviceGrayRgbAsSrgb;
        let budget = MemoryBudget::new(100_000);
        let mut checkpoints = 0;
        let reference = decode_eps_document(CODE, 1., policy, limits(), &budget, || {
            checkpoints += 1;
            false
        })
        .unwrap();
        let RasterPixels::Rgba8(expected) = reference.pixels() else {
            panic!()
        };
        for stop in 1..=checkpoints {
            let root = MemoryBudget::new(100_000);
            let mut calls = 0;
            let output = decode_eps_document(CODE, 1., policy, limits(), &root, || {
                calls += 1;
                calls >= stop
            });
            let error = output.unwrap_err();
            assert!(
                error.to_string().contains("cancel"),
                "checkpoint={stop}: {error:?}"
            );
            assert_eq!(root.used(), 0, "checkpoint={stop}");
            let retry = decode_eps_document(CODE, 1., policy, limits(), &root, || false).unwrap();
            let RasterPixels::Rgba8(actual) = retry.pixels() else {
                panic!()
            };
            assert_eq!(&actual[..], &expected[..]);
            drop(retry);
            assert_eq!(root.used(), 0);
        }
        drop(reference);
        assert_eq!(budget.used(), 0);
        eprintln!(
            "EPS staged document: {checkpoints} cancellation checkpoints, exact retries, final roots=0"
        );
    }

    #[test]
    fn bounded_file_source_cap_and_retained_output_share_root() {
        let path = std::env::temp_dir().join(format!(
            "rrrah-eps-import-{}-{}.eps",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, CODE).unwrap();
        let request = DecodeRequest::new(&path);
        let policy = EpsRasterColorPolicy::DeviceGrayRgbAsSrgb;
        let refused = MemoryBudget::new(100_000);
        let mut small = limits();
        small.max_source_bytes = CODE.len() - 1;
        assert!(matches!(
            decode_eps_file_document(&request, 1., policy, small, &refused),
            Err(EpsDocumentError::File(DecodeError::InputTooLarge { .. }))
        ));
        assert_eq!(refused.peak(), 0);
        let tiny = MemoryBudget::new(CODE.len() as u64 - 1);
        assert!(decode_eps_file_document(&request, 1., policy, limits(), &tiny).is_err());
        assert_eq!(tiny.used(), 0);
        let root = MemoryBudget::new(100_000);
        let raster = decode_eps_file_document(&request, 1., policy, limits(), &root).unwrap();
        assert_eq!(root.used(), 64);
        assert!(root.peak() > CODE.len() as u64 + 64);
        drop(raster);
        assert_eq!(root.used(), 0);
        std::fs::remove_file(path).unwrap();
    }
    fn limits() -> EpsDocumentLimits {
        EpsDocumentLimits {
            vm: EpsVmLimits {
                max_operands: 64,
                max_dictionary_entries: 16,
                max_execution_frames: 8,
                max_work: 10000,
            },
            graphics: EpsGraphicsLimits {
                max_nodes: 16,
                max_paints: 4,
                max_saved_states: 0,
            },
            ..EpsDocumentLimits::default()
        }
    }
    const CODE:&[u8]=b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: -2 -3 2 1\n%%EndComments\n1 0 0 setrgbcolor -2 -3 moveto 2 -3 lineto 2 1 lineto -2 1 lineto closepath fill\n%%EOF\n";
    #[test]
    fn native_document_negative_origin_density_and_output_lifetime() {
        let root = MemoryBudget::new(100_000);
        for density in [1., 2.] {
            let raster = decode_eps_document(
                CODE,
                density,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || false,
            )
            .unwrap();
            let RasterPixels::Rgba8(pixels) = raster.pixels() else {
                panic!()
            };
            assert!(pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
            assert_eq!(pixels.len(), (4. * density * 4. * density * 4.) as usize);
            assert_eq!(root.used(), pixels.len() as u64);
            let last = raster.clone();
            drop(raster);
            assert!(root.used() > 0);
            drop(last);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn for_loop_draws_exact_document_stripes_and_releases_memory() {
        let code = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 4 4\n%%EndComments\n1 0 0 setrgbcolor 0 2 2 {0 1 4 rectfill} for\n%%EOF\n";
        let root = MemoryBudget::new(100_000);
        for density in [1., 2.] {
            let raster = decode_eps_document(
                code,
                density,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || false,
            )
            .unwrap();
            let RasterPixels::Rgba8(pixels) = raster.pixels() else {
                panic!()
            };
            let width = (4. * density) as usize;
            for (i, pixel) in pixels.chunks_exact(4).enumerate() {
                assert_eq!(
                    pixel,
                    if (i % width / density as usize) % 2 == 0 {
                        &[255, 0, 0, 255]
                    } else {
                        &[0, 0, 0, 0]
                    }
                );
            }
            drop(raster);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn initgraphics_clears_clip_and_path_but_keeps_document_mapping() {
        let code = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: -2 -3 2 1\n%%EndComments\n-2 -3 2 4 rectclip 0.75 setgray 7 setlinewidth -2 -3 moveto 10 20 translate 0 0 scale initgraphics -2 -3 4 4 rectfill\n%%EOF\n";
        let root = MemoryBudget::new(100_000);
        for density in [1., 2.] {
            let raster = decode_eps_document(
                code,
                density,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || false,
            )
            .unwrap();
            let RasterPixels::Rgba8(pixels) = raster.pixels() else {
                panic!()
            };
            assert!(pixels.chunks_exact(4).all(|p| p == [0, 0, 0, 255]));
            drop(raster);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn initmatrix_keeps_document_origin_density_and_clip() {
        let code = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: -2 -3 2 1\n%%EndComments\n-2 -3 2 4 rectclip 1 0 0 setrgbcolor 10 20 translate 0 0 scale initmatrix -2 -3 4 4 rectfill\n%%EOF\n";
        let root = MemoryBudget::new(100_000);
        for density in [1., 2.] {
            let raster = decode_eps_document(
                code,
                density,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || false,
            )
            .unwrap();
            let RasterPixels::Rgba8(pixels) = raster.pixels() else {
                panic!()
            };
            let width = (4. * density) as usize;
            for (i, pixel) in pixels.chunks_exact(4).enumerate() {
                assert_eq!(
                    pixel,
                    if i % width < width / 2 {
                        &[255, 0, 0, 255]
                    } else {
                        &[0, 0, 0, 0]
                    }
                );
            }
            drop(raster);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn computed_numeric_coordinates_match_literal_document_pixels() {
        let computed = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: -2 -3 2 1\n%%EndComments\n1 0 0 setrgbcolor -5 2 idiv -7 4 mod moveto 4 sqrt -3 lineto 2 1.2 floor lineto -2 0.6 round lineto closepath fill\n%%EOF\n";
        let root = MemoryBudget::new(100_000);
        let decode = |code| {
            decode_eps_document(
                code,
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || false,
            )
            .unwrap()
        };
        let expected = decode(CODE);
        let actual = decode(computed);
        let (RasterPixels::Rgba8(expected_pixels), RasterPixels::Rgba8(actual_pixels)) =
            (expected.pixels(), actual.pixels())
        else {
            panic!()
        };
        assert_eq!(&expected_pixels[..], &actual_pixels[..]);
        drop(expected);
        drop(actual);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn rectangle_operator_pixels_and_device_point_without_save_slots() {
        let root = MemoryBudget::new(100_000);
        for (rect, path) in [
            (
                "-2 -3 4 4 rectfill",
                "-2 -3 moveto 2 -3 lineto 2 1 lineto -2 1 lineto closepath fill",
            ),
            (
                "2 1 -4 -4 rectfill",
                "2 1 moveto -2 1 lineto -2 -3 lineto 2 -3 lineto closepath fill",
            ),
            (
                "-1 -2 2 2 rectstroke",
                "-1 -2 moveto 1 -2 lineto 1 0 lineto -1 0 lineto closepath stroke",
            ),
            (
                "0 0 0 0 rectfill",
                "0 0 moveto 0 0 lineto 0 0 lineto 0 0 lineto closepath fill",
            ),
        ] {
            let decode = |body| {
                let code = format!(
                    "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: -2 -3 2 1\n%%EndComments\n1 0 0 setrgbcolor 1 setlinewidth {body}\n%%EOF\n"
                );
                decode_eps_document(
                    code.as_bytes(),
                    1.,
                    EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                    limits(),
                    &root,
                    || false,
                )
                .unwrap()
            };
            let actual = decode(rect);
            let expected = decode(path);
            let (RasterPixels::Rgba8(a), RasterPixels::Rgba8(e)) = (actual.pixels(), expected.pixels())
            else {
                panic!()
            };
            if rect == "0 0 0 0 rectfill" {
                assert!(e.iter().all(|v| *v == 0));
                for (index, pixel) in a.chunks_exact(4).enumerate() {
                    assert_eq!(
                        pixel,
                        if index == 2 {
                            &[255, 0, 0, 255]
                        } else {
                            &[0, 0, 0, 0]
                        }
                    );
                }
            } else {
                assert_eq!(&a[..], &e[..], "{rect}");
            }
            drop(actual);
            drop(expected);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn imported_rectangles_and_showpage_match_independent_ghostscript_pixels() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/eps/import-pixel-ghostscript-reference.json"
        ))
        .unwrap();
        let cases = reference["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 5);
        let root = MemoryBudget::new(32 * 1024 * 1024);
        for case in cases {
            let source = format!(
                "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 8 8\n%%EndComments\n{}\n%%EOF\n",
                case["source"].as_str().unwrap()
            );
            let raster = decode_eps_document(
                source.as_bytes(),
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                EpsDocumentLimits::default(),
                &root,
                || false,
            )
            .unwrap();
            let RasterPixels::Rgba8(pixels) = raster.pixels() else {
                panic!()
            };
            let rgb = case["rgb"].as_array().unwrap();
            assert_eq!(pixels.len(), 256);
            assert_eq!(rgb.len(), 192);
            for (i, pixel) in pixels.chunks_exact(4).enumerate() {
                let expected = [
                    rgb[i * 3].as_u64().unwrap() as u8,
                    rgb[i * 3 + 1].as_u64().unwrap() as u8,
                    rgb[i * 3 + 2].as_u64().unwrap() as u8,
                    255,
                ];
                assert_eq!(pixel, expected, "{} pixel {i}", case["name"]);
            }
            drop(raster);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn imported_showpage_keeps_complete_document_pixels() {
        let root = MemoryBudget::new(100_000);
        let code = std::str::from_utf8(CODE)
            .unwrap()
            .replace("1 0 0 setrgbcolor", "showpage 1 0 0 setrgbcolor")
            .replace("%%EOF", "showpage /flush /showpage load def flush\n%%EOF");
        let decode = |bytes| {
            decode_eps_document(
                bytes,
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || false,
            )
            .unwrap()
        };
        let expected = decode(CODE);
        let actual = decode(code.as_bytes());
        let (RasterPixels::Rgba8(a), RasterPixels::Rgba8(e)) = (actual.pixels(), expected.pixels()) else {
            panic!()
        };
        assert_eq!(&a[..], &e[..]);
        drop(actual);
        drop(expected);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn document_errors_do_not_return_partial_preview_or_output() {
        let root = MemoryBudget::new(100_000);
        assert!(matches!(
            decode_eps_document(
                CODE,
                0.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || false
            ),
            Err(EpsDocumentError::Dimensions)
        ));
        let mut small = limits();
        small.raster.fill.max_pixels = 15;
        assert!(matches!(
            decode_eps_document(
                CODE,
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                small,
                &root,
                || false
            ),
            Err(EpsDocumentError::Dimensions)
        ));
        assert_eq!(root.peak(), 0);
        let refused = MemoryBudget::new(1);
        assert!(
            decode_eps_document(
                CODE,
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &refused,
                || false
            )
            .is_err()
        );
        assert_eq!(refused.used(), 0);
        assert!(
            decode_eps_document(
                CODE,
                1.,
                EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
                limits(),
                &root,
                || root.used() != 0
            )
            .is_err()
        );
        assert_eq!(root.used(), 0);
    }
}
