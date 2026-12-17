[group("rrrah_bench")]
[bench(baseline, warmup=2, iters=200)]
fn bench_linear_rgb_to_srgb_rec2020() -> num {
  mut xy = f64_buf(8)
  xy[0] = 0.708; xy[1] = 0.292
  xy[2] = 0.170; xy[3] = 0.797
  xy[4] = 0.131; xy[5] = 0.046
  xy[6] = 0.3127; xy[7] = 0.3290
  let m = linear_rgb_to_srgb_from_xy(xy)
  return m.m00
}

[bench(warmup=2, iters=10)]
fn bench_develop_buffer_1k() -> num {
  mut src = f64_buf(3072)
  mut dst = f64_buf(3072)
  for k in irange(0, 1024) {
    src[k * 3] = 0.40
    src[k * 3 + 1] = 0.25
    src[k * 3 + 2] = 0.15
  }
  develop_buffer(src, dst, 1024, EditParams { exposure_stops: 0.25, contrast: 1.05, saturation: 1.0 })
  return dst[0]
}
