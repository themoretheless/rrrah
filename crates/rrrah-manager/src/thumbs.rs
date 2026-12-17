//! Thumbnail decoding for the library grid.
//!
//! Decoding runs on a small worker pool; the UI thread only uploads finished
//! RGBA8 buffers. The raster path mirrors the viewer's cover-thumbnail
//! contract: prepare to linear sRGB, sample the longest edge, encode back to
//! sRGB for display. RAW files are developed from the sensor mosaic, never
//! from their embedded JPEG.

use std::{
    path::PathBuf,
    thread::{JoinHandle, spawn},
};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rrrah_core::RasterPixels;
use rrrah_decode::{DecodeRequest, DecodedImage};

pub const THUMB_EDGE: u32 = 256;

#[derive(Debug, Clone)]
pub struct ThumbJob {
    pub uuid: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Thumbnail {
    pub uuid: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Longest edge of the thumbnail for an image of `width` x `height`.
#[must_use]
pub fn target_size(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let edge = edge.max(1);
    if width == 0 || height == 0 {
        return (1, 1);
    }
    let long_edge = width.max(height);
    if long_edge <= edge {
        return (width, height);
    }
    let scale = |dimension: u32| {
        u32::try_from(
            u64::from(dimension)
                .saturating_mul(u64::from(edge))
                .div_ceil(u64::from(long_edge)),
        )
        .unwrap_or(edge)
        .max(1)
    };
    (scale(width), scale(height))
}

pub fn load(job: &ThumbJob, edge: u32) -> Option<Thumbnail> {
    load_with_source_size(job, edge).map(|(_, _, thumb)| thumb)
}

pub fn load_with_source_size(job: &ThumbJob, edge: u32) -> Option<(u32, u32, Thumbnail)> {
    let request = DecodeRequest::new(&job.path);
    let decoded = rrrah_decode::decode_image(&request).ok()?;
    let (src_w, src_h, width, height, rgba) = match decoded {
        DecodedImage::Raster(raster) => {
            let sw = raster.width();
            let sh = raster.height();
            let (width, height, rgba) = raster_thumbnail(&raster, edge)?;
            (sw, sh, width, height, rgba)
        }
        DecodedImage::Sensor(output) => {
            let (sw, sh) = output.mosaic.metadata.display_dimensions();
            let (width, height) = output.mosaic.metadata.thumbnail_dimensions(edge);
            let rgba = output.mosaic.thumbnail_rgba8_with_cancel(edge, &|| false);
            let expected = width as usize * height as usize * 4;
            if rgba.len() != expected {
                return None;
            }
            (sw, sh, width, height, rgba)
        }
    };
    Some((
        src_w,
        src_h,
        Thumbnail {
            uuid: job.uuid.clone(),
            width,
            height,
            rgba,
        },
    ))
}

/// Reduces the decoded raster to the thumbnail size *before* the display
/// colour preparation. Preparation converts every source pixel to linear
/// f32 RGBA, so on a 12 MP photo it would allocate ~192 MB and run the
/// transfer function over all pixels just to sample 256×192 of them. Sampling
/// the native pixels first is per-pixel equivalent (nearest neighbour either
/// way) and touches only the thumbnail's worth of pixels.
fn raster_thumbnail(raster: &rrrah_core::DecodedRaster, edge: u32) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = target_size(raster.width(), raster.height(), edge);
    if width < raster.width() || height < raster.height() {
        let reduced = reduce_raster(raster, width, height)?;
        let prepared = rrrah_decode::prepare_raster_for_display(&reduced).ok()?;
        return raster_rgba(&prepared, edge);
    }
    let prepared = rrrah_decode::prepare_raster_for_display(raster).ok()?;
    raster_rgba(&prepared, edge)
}

fn reduce_raster(
    raster: &rrrah_core::DecodedRaster,
    width: u32,
    height: u32,
) -> Option<rrrah_core::DecodedRaster> {
    let sw = raster.width();
    let sh = raster.height();
    let pixels = match raster.pixels() {
        RasterPixels::Rgba8(source) => {
            RasterPixels::Rgba8(std::sync::Arc::new(sample_rgba(source, sw, sh, width, height)).into())
        }
        RasterPixels::Rgba16(source) => {
            RasterPixels::Rgba16(std::sync::Arc::new(sample_rgba(source, sw, sh, width, height)).into())
        }
        RasterPixels::Rgba32Float(source) => {
            RasterPixels::Rgba32Float(std::sync::Arc::new(sample_rgba(source, sw, sh, width, height)).into())
        }
    };
    let reduced = rrrah_core::DecodedRaster::new(width, height, pixels, raster.color_space().clone()).ok()?;
    reduced.with_alpha_association(raster.alpha_association()).ok()
}

fn sample_rgba<T: Copy>(source: &[T], sw: u32, sh: u32, width: u32, height: u32) -> Vec<T> {
    let pixel_len = width as usize * height as usize * 4;
    if pixel_len == 0 || source.len() < 4 {
        return Vec::new();
    }
    if sw == width && sh == height && source.len() >= pixel_len {
        return source[..pixel_len].to_vec();
    }
    let sw_usize = sw as usize;
    let sx_map: Vec<usize> = (0..width)
        .map(|x| (u64::from(x) * u64::from(sw) / u64::from(width)) as usize * 4)
        .collect();
    let row_stride_out = width as usize * 4;
    let mut out = vec![source[0]; pixel_len];
    for (y, out_row) in out.chunks_exact_mut(row_stride_out).enumerate() {
        let sy = (u64::from(y as u32) * u64::from(sh) / u64::from(height)) as usize;
        let row = &source[sy * sw_usize * 4..];
        for (dst, &sx_off) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(&sx_map) {
            dst.copy_from_slice(&row[sx_off..sx_off + 4]);
        }
    }
    out
}

fn srgb_sqrt_lut() -> &'static [f32; 1025] {
    static LUT: std::sync::OnceLock<[f32; 1025]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0.0_f32; 1025];
        for (i, slot) in table.iter_mut().enumerate() {
            let linear = (i as f32 / 1024.0).powi(2);
            *slot = 1.055 * linear.powf(1.0 / 2.4) - 0.055;
        }
        table
    })
}

#[inline]
fn linear_to_srgb_f32(linear: f32) -> f32 {
    if linear <= 0.0 {
        return 0.0;
    }
    if linear >= 1.0 {
        return 1.0;
    }
    if linear <= 0.003_130_8 {
        return linear * 12.92;
    }
    let lut = srgb_sqrt_lut();
    let pos = linear.sqrt() * 1024.0;
    let idx = (pos as usize).min(1023);
    let frac = pos - idx as f32;
    lut[idx] + frac * (lut[idx + 1] - lut[idx])
}

#[inline]
fn linear_to_srgb_u8(linear: f32) -> u8 {
    (linear_to_srgb_f32(linear) * 255.0).round() as u8
}

fn raster_rgba(raster: &rrrah_core::DecodedRaster, edge: u32) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = target_size(raster.width(), raster.height(), edge);
    let source_width = raster.width().max(1);
    let source_height = raster.height().max(1);
    let byte_len = width as usize * height as usize * 4;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(byte_len).ok()?;
    let exact_size = width == source_width && height == source_height;

    if exact_size {
        match raster.pixels() {
            RasterPixels::Rgba32Float(source) => {
                rgba.resize(byte_len, 255);
                for (dst, src) in rgba
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(source.as_chunks::<4>().0)
                {
                    let alpha = src[3];
                    if alpha >= 1.0 {
                        dst[0] = linear_to_srgb_u8(src[0]);
                        dst[1] = linear_to_srgb_u8(src[1]);
                        dst[2] = linear_to_srgb_u8(src[2]);
                    } else {
                        let bg = 0.018 * (1.0 - alpha);
                        dst[0] = linear_to_srgb_u8(src[0] * alpha + bg);
                        dst[1] = linear_to_srgb_u8(src[1] * alpha + bg);
                        dst[2] = linear_to_srgb_u8(src[2] * alpha + bg);
                    }
                }
            }
            RasterPixels::Rgba8(source) => {
                rgba.extend_from_slice(&source[..byte_len]);
            }
            RasterPixels::Rgba16(source) => {
                rgba.resize(byte_len, 255);
                for (dst, src) in rgba
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(source.as_chunks::<4>().0)
                {
                    dst[0] = (src[0] >> 8) as u8;
                    dst[1] = (src[1] >> 8) as u8;
                    dst[2] = (src[2] >> 8) as u8;
                }
            }
        }
        return Some((width, height, rgba));
    }

    let sw_usize = source_width as usize;
    let row_stride_out = width as usize * 4;
    let sx_map: Vec<usize> = (0..width)
        .map(|x| (u64::from(x) * u64::from(source_width) / u64::from(width)) as usize * 4)
        .collect();
    rgba.resize(byte_len, 255);

    match raster.pixels() {
        RasterPixels::Rgba32Float(source) => {
            for (y, out_row) in rgba.chunks_exact_mut(row_stride_out).enumerate() {
                let sy = (u64::from(y as u32) * u64::from(source_height) / u64::from(height)) as usize;
                let row = &source[sy * sw_usize * 4..];
                for (dst, &sx_off) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(&sx_map) {
                    let alpha = row[sx_off + 3];
                    if alpha >= 1.0 {
                        dst[0] = linear_to_srgb_u8(row[sx_off]);
                        dst[1] = linear_to_srgb_u8(row[sx_off + 1]);
                        dst[2] = linear_to_srgb_u8(row[sx_off + 2]);
                    } else {
                        let bg = 0.018 * (1.0 - alpha);
                        dst[0] = linear_to_srgb_u8(row[sx_off] * alpha + bg);
                        dst[1] = linear_to_srgb_u8(row[sx_off + 1] * alpha + bg);
                        dst[2] = linear_to_srgb_u8(row[sx_off + 2] * alpha + bg);
                    }
                }
            }
        }
        RasterPixels::Rgba8(source) => {
            for (y, out_row) in rgba.chunks_exact_mut(row_stride_out).enumerate() {
                let sy = (u64::from(y as u32) * u64::from(source_height) / u64::from(height)) as usize;
                let row = &source[sy * sw_usize * 4..];
                for (dst, &sx_off) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(&sx_map) {
                    dst.copy_from_slice(&row[sx_off..sx_off + 4]);
                }
            }
        }
        RasterPixels::Rgba16(source) => {
            for (y, out_row) in rgba.chunks_exact_mut(row_stride_out).enumerate() {
                let sy = (u64::from(y as u32) * u64::from(source_height) / u64::from(height)) as usize;
                let row = &source[sy * sw_usize * 4..];
                for (dst, &sx_off) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(&sx_map) {
                    dst[0] = (row[sx_off] >> 8) as u8;
                    dst[1] = (row[sx_off + 1] >> 8) as u8;
                    dst[2] = (row[sx_off + 2] >> 8) as u8;
                }
            }
        }
    }
    Some((width, height, rgba))
}

/// A bounded worker pool: jobs are submitted per visible tile and results are
/// drained by the UI thread.
#[derive(Debug)]
pub struct ThumbService {
    jobs: Option<Sender<ThumbJob>>,
    results: Receiver<Thumbnail>,
    failures: Receiver<String>,
    workers: Vec<JoinHandle<()>>,
}

impl ThumbService {
    #[cfg(test)]
    #[must_use]
    pub fn spawn(workers: usize, edge: u32) -> Self {
        Self::spawn_with_wakeup(workers, edge, crate::jobs::Wakeup::none())
    }

    #[must_use]
    pub fn spawn_with_wakeup(workers: usize, edge: u32, wakeup: crate::jobs::Wakeup) -> Self {
        let (job_tx, job_rx) = unbounded::<ThumbJob>();
        let (result_tx, result_rx) = unbounded::<Thumbnail>();
        let (failure_tx, failure_rx) = unbounded::<String>();
        let mut handles = Vec::new();
        for worker in 0..workers.max(1) {
            let job_rx = job_rx.clone();
            let result_tx = result_tx.clone();
            let failure_tx = failure_tx.clone();
            let wakeup = wakeup.clone();
            let handle = spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    if let Some(thumbnail) = load(&job, edge) {
                        if result_tx.send(thumbnail).is_err() {
                            break;
                        }
                        wakeup.notify();
                    } else {
                        if failure_tx.send(job.uuid).is_err() {
                            break;
                        }
                        wakeup.notify();
                    }
                }
                let _ = worker;
            });
            handles.push(handle);
        }
        Self {
            jobs: Some(job_tx),
            results: result_rx,
            failures: failure_rx,
            workers: handles,
        }
    }

    pub fn submit(&self, job: ThumbJob) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    pub fn try_recv(&self) -> Option<Thumbnail> {
        self.results.try_recv().ok()
    }

    /// UUID of a job whose preview could not be decoded (missing file, an
    /// unsupported container, or a decoder error). The UI uses this to stop
    /// showing a loading placeholder forever.
    pub fn try_recv_failure(&self) -> Option<String> {
        self.failures.try_recv().ok()
    }
}

impl Drop for ThumbService {
    fn drop(&mut self) {
        self.jobs.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn target_size_preserves_aspect() {
        assert_eq!(target_size(4000, 3000, 256), (256, 192));
        assert_eq!(target_size(3000, 4000, 256), (192, 256));
        assert_eq!(target_size(100, 50, 256), (100, 50));
        assert_eq!(target_size(0, 0, 256), (1, 1));
        assert_eq!(target_size(1000, 10, 64), (64, 1));
    }

    #[test]
    fn decodes_png_into_rgba8() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample.png");
        let image: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_fn(64, 48, |x, y| Rgba([x as u8 * 4, y as u8 * 5, 128, 255]));
        image.save(&path).unwrap();
        let thumbnail = load(
            &ThumbJob {
                uuid: "A".into(),
                path,
            },
            256,
        )
        .expect("png thumbnail");
        assert_eq!((thumbnail.width, thumbnail.height), (64, 48));
        assert_eq!(thumbnail.rgba.len(), 64 * 48 * 4);
        assert_eq!(thumbnail.uuid, "A");
    }

    #[test]
    fn downscales_large_images_to_the_edge() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("big.png");
        let image: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_fn(1000, 500, |_, _| Rgba([10, 20, 30, 255]));
        image.save(&path).unwrap();
        let thumbnail = load(
            &ThumbJob {
                uuid: "B".into(),
                path,
            },
            64,
        )
        .expect("png thumbnail");
        assert_eq!((thumbnail.width, thumbnail.height), (64, 32));
        assert_eq!(thumbnail.rgba.len(), 64 * 32 * 4);
    }

    #[test]
    fn missing_file_is_not_a_thumbnail() {
        assert!(
            load(
                &ThumbJob {
                    uuid: "C".into(),
                    path: PathBuf::from("/nonexistent/none.png"),
                },
                64
            )
            .is_none()
        );
    }

    #[test]
    fn worker_pool_delivers_results() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.png");
        let image: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(8, 8, |_, _| Rgba([1, 2, 3, 255]));
        image.save(&path).unwrap();
        let service = ThumbService::spawn(2, 32);
        service.submit(ThumbJob {
            uuid: "D".into(),
            path,
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(thumbnail) = service.try_recv() {
                assert_eq!(thumbnail.uuid, "D");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "worker produced nothing");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn worker_pool_reports_failed_jobs() {
        let service = ThumbService::spawn(1, 32);
        service.submit(ThumbJob {
            uuid: "missing".into(),
            path: PathBuf::from("/nonexistent/none.png"),
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(uuid) = service.try_recv_failure() {
                assert_eq!(uuid, "missing");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "worker reported no failure");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(service.try_recv().is_none(), "a failed job is not a thumbnail");
    }

    #[test]
    fn pre_reduced_raster_matches_full_prepare_then_sample() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gradient.png");
        let image: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(1024, 768, |x, y| {
            Rgba([
                (x * 3 % 256) as u8,
                (y * 5 % 256) as u8,
                ((x + y) / 6 % 256) as u8,
                (255 - (x % 256)) as u8,
            ])
        });
        image.save(&path).unwrap();
        let request = DecodeRequest::new(&path);
        let DecodedImage::Raster(raster) = rrrah_decode::decode_image(&request).unwrap() else {
            panic!("expected raster");
        };
        for edge in [64u32, 256, 1024] {
            let expected = {
                let prepared = rrrah_decode::prepare_raster_for_display(&raster).unwrap();
                raster_rgba(&prepared, edge).unwrap()
            };
            let actual = raster_thumbnail(&raster, edge).unwrap();
            assert_eq!(actual.0, expected.0, "width at edge {edge}");
            assert_eq!(actual.1, expected.1, "height at edge {edge}");
            assert_eq!(actual.2, expected.2, "pixels at edge {edge}");
        }
    }

    #[test]
    #[ignore = "release microbenchmark for thumbnail downscale + linear->sRGB LUT"]
    fn bench_raster_thumbnail_release() {
        use std::{hint::black_box, time::Instant};

        let width = 2048_u32;
        let height = 1536_u32;
        let mut raw = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..height {
            for x in 0..width {
                let r = ((x * 5 + y * 3) % 256) as u8;
                let g = ((x * 2 + y * 7) % 256) as u8;
                let b = ((x ^ y) % 256) as u8;
                let a = if (x + y) % 17 == 0 { 220 } else { 255 };
                raw.extend_from_slice(&[r, g, b, a]);
            }
        }
        let raster = rrrah_core::DecodedRaster::new(
            width,
            height,
            RasterPixels::Rgba8(std::sync::Arc::new(raw).into()),
            rrrah_core::RasterColorSpace::Srgb,
        )
        .expect("decoded raster");

        let mut hasher = blake3::Hasher::new();
        for edge in [256_u32, 1024_u32] {
            for _ in 0..5 {
                black_box(raster_thumbnail(&raster, edge));
            }
            let mut times_ms = Vec::with_capacity(15);
            let mut last = None;
            for _ in 0..15 {
                let t0 = Instant::now();
                let out = black_box(raster_thumbnail(&raster, edge).expect("thumb"));
                times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                last = Some(out);
            }
            times_ms.sort_by(f64::total_cmp);
            let median = times_ms[times_ms.len() / 2];
            let p95 = times_ms[(times_ms.len() * 95 / 100).min(times_ms.len() - 1)];
            let (tw, th, bytes) = last.expect("result");
            hasher.update(&tw.to_le_bytes());
            hasher.update(&th.to_le_bytes());
            hasher.update(&bytes);
            println!("raster_thumbnail edge={edge:<4} ({tw}x{th}) median={median:8.3} ms   p95={p95:8.3} ms");
        }
        println!("THUMB_DIGEST blake3={}", &hasher.finalize().to_hex()[..16]);
    }

    #[test]
    fn linear_to_srgb_u8_matches_reference_powf() {
        for srgb in 0..=255_u8 {
            let v = f32::from(srgb) / 255.0;
            let linear = if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            };
            assert_eq!(
                linear_to_srgb_u8(linear),
                srgb,
                "roundtrip mismatch at srgb={srgb}"
            );
        }

        let mut max_abs_err = 0.0_f32;
        for i in 0..=10_000_u32 {
            let linear = i as f32 / 10_000.0;
            let expected = if linear <= 0.003_130_8 {
                linear * 12.92
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            let err = (linear_to_srgb_f32(linear) - expected).abs();
            if err > max_abs_err {
                max_abs_err = err;
            }
        }
        assert!(
            max_abs_err < 1e-3 / 255.0,
            "max sqrt-LUT error too large: {max_abs_err}"
        );
    }
}
