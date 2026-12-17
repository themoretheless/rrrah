// Pure Rush port of rrrah-develop scene-linear exposure, contrast, saturation, ACES tone map, and display buffer pipeline.

struct EditParams {
  exposure_stops: num,
  contrast: num,
  saturation: num,
}

fn edit_params_default() -> EditParams {
  return EditParams {
    exposure_stops: 0.0,
    contrast: 1.0,
    saturation: 1.0,
  }
}

fn apply_exposure(rgb: Rgb3, stops: num) -> Rgb3 {
  if !is_finite_f64(stops) { return rgb3(rgb.x, rgb.y, rgb.z) }
  let gain = exp2(stops)
  return rgb3(rgb.x * gain, rgb.y * gain, rgb.z * gain)
}

fn _contrast_chan(c: num, contrast: num) -> num {
  let pivot = 0.18
  mut v = pivot + (c - pivot) * contrast
  if v < 0.0 { v = 0.0 }
  return v
}

fn apply_contrast(rgb: Rgb3, contrast: num) -> Rgb3 {
  if !is_finite_f64(contrast) { return rgb3(rgb.x, rgb.y, rgb.z) }
  return rgb3(
    _contrast_chan(rgb.x, contrast),
    _contrast_chan(rgb.y, contrast),
    _contrast_chan(rgb.z, contrast),
  )
}

fn apply_saturation(rgb: Rgb3, sat: num) -> Rgb3 {
  if !is_finite_f64(sat) { return rgb3(rgb.x, rgb.y, rgb.z) }
  let luma = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z
  mut r = luma + (rgb.x - luma) * sat
  mut g = luma + (rgb.y - luma) * sat
  mut b = luma + (rgb.z - luma) * sat
  if r < 0.0 { r = 0.0 }
  if g < 0.0 { g = 0.0 }
  if b < 0.0 { b = 0.0 }
  return rgb3(r, g, b)
}

fn develop_pixel(rgb: Rgb3, p: EditParams) -> Rgb3 {
  let e = apply_exposure(rgb, p.exposure_stops)
  let c = apply_contrast(e, p.contrast)
  let s = apply_saturation(c, p.saturation)
  let tm = aces_tone_map(s)
  return rgb3(srgb_oetf(tm.x), srgb_oetf(tm.y), srgb_oetf(tm.z))
}

fn develop_buffer(src: f64_buf, mut dst: f64_buf, n_pixels: int, p: EditParams) -> int {
  if n_pixels <= 0 { return 0 }
  let need = n_pixels * 3
  if len(src) < need || len(dst) < need { return -1 }
  let gain = exp2(p.exposure_stops)
  for idx in irange(0, n_pixels) {
    let base = idx * 3
    let raw = rgb3(src[base] * gain, src[base + 1] * gain, src[base + 2] * gain)
    let con = apply_contrast(raw, p.contrast)
    let sat = apply_saturation(con, p.saturation)
    let tm = aces_tone_map(sat)
    dst[base] = srgb_oetf(tm.x)
    dst[base + 1] = srgb_oetf(tm.y)
    dst[base + 2] = srgb_oetf(tm.z)
  }
  return n_pixels
}
