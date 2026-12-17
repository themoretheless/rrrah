use math

// Pure Rush port of rrrah-color core colorimetry & Bradford chromatic adaptation.

struct Rgb3 {
  x: num,
  y: num,
  z: num,
}

struct Mat3 {
  m00: num, m01: num, m02: num,
  m10: num, m11: num, m12: num,
  m20: num, m21: num, m22: num,
  valid: int,
}

fn is_finite_f64(x: num) -> int {
  if x - x == 0.0 { return 1 }
  return 0
}

fn rgb3(x: num, y: num, z: num) -> Rgb3 {
  return Rgb3 { x: x, y: y, z: z }
}

fn mat3_invalid() -> Mat3 {
  return Mat3 {
    m00: 0.0, m01: 0.0, m02: 0.0,
    m10: 0.0, m11: 0.0, m12: 0.0,
    m20: 0.0, m21: 0.0, m22: 0.0,
    valid: 0,
  }
}

fn mat3_apply(m: Mat3, v: Rgb3) -> Rgb3 {
  return Rgb3 {
    x: m.m00 * v.x + m.m01 * v.y + m.m02 * v.z,
    y: m.m10 * v.x + m.m11 * v.y + m.m12 * v.z,
    z: m.m20 * v.x + m.m21 * v.y + m.m22 * v.z,
  }
}

fn mat3_mul(a: Mat3, b: Mat3) -> Mat3 {
  if !a.valid || !b.valid { return mat3_invalid() }
  return Mat3 {
    m00: a.m00 * b.m00 + a.m01 * b.m10 + a.m02 * b.m20,
    m01: a.m00 * b.m01 + a.m01 * b.m11 + a.m02 * b.m21,
    m02: a.m00 * b.m02 + a.m01 * b.m12 + a.m02 * b.m22,
    m10: a.m10 * b.m00 + a.m11 * b.m10 + a.m12 * b.m20,
    m11: a.m10 * b.m01 + a.m11 * b.m11 + a.m12 * b.m21,
    m12: a.m10 * b.m02 + a.m11 * b.m12 + a.m12 * b.m22,
    m20: a.m20 * b.m00 + a.m21 * b.m10 + a.m22 * b.m20,
    m21: a.m20 * b.m01 + a.m21 * b.m11 + a.m22 * b.m21,
    m22: a.m20 * b.m02 + a.m21 * b.m12 + a.m22 * b.m22,
    valid: 1,
  }
}

fn mat3_det(m: Mat3) -> num {
  if !m.valid { return 0.0 }
  return m.m00 * (m.m11 * m.m22 - m.m12 * m.m21) - m.m01 * (m.m10 * m.m22 - m.m12 * m.m20) + m.m02 * (m.m10 * m.m21 - m.m11 * m.m20)
}

fn mat3_inv(m: Mat3) -> Mat3 {
  if !m.valid { return mat3_invalid() }
  let a = m.m00; let b = m.m01; let c = m.m02
  let d = m.m10; let e = m.m11; let f = m.m12
  let g = m.m20; let h = m.m21; let i = m.m22
  let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
  if !is_finite_f64(det) || abs(det) < 0.00000001 {
    return mat3_invalid()
  }
  let inv_d = 1.0 / det
  return Mat3 {
    m00: (e * i - f * h) * inv_d,
    m01: (c * h - b * i) * inv_d,
    m02: (b * f - c * e) * inv_d,
    m10: (f * g - d * i) * inv_d,
    m11: (a * i - c * g) * inv_d,
    m12: (c * d - a * f) * inv_d,
    m20: (d * h - e * g) * inv_d,
    m21: (b * g - a * h) * inv_d,
    m22: (a * e - b * d) * inv_d,
    valid: 1,
  }
}

fn mat3_bradford() -> Mat3 {
  return Mat3 {
    m00: 0.8951,  m01: 0.2664,  m02: -0.1614,
    m10: -0.7502, m11: 1.7135,  m12: 0.0367,
    m20: 0.0389,  m21: -0.0685, m22: 1.0296,
    valid: 1,
  }
}

fn bradford_adapt(src_white: Rgb3, dst_white: Rgb3) -> Mat3 {
  if !is_finite_f64(src_white.x) || !is_finite_f64(src_white.y) || !is_finite_f64(src_white.z) {
    return mat3_invalid()
  }
  if !is_finite_f64(dst_white.x) || !is_finite_f64(dst_white.y) || !is_finite_f64(dst_white.z) {
    return mat3_invalid()
  }
  if src_white.x <= 0.0 || src_white.y <= 0.0 || src_white.z <= 0.0 { return mat3_invalid() }
  if dst_white.x <= 0.0 || dst_white.y <= 0.0 || dst_white.z <= 0.0 { return mat3_invalid() }

  let b = mat3_bradford()
  let sc = mat3_apply(b, src_white)
  let dc = mat3_apply(b, dst_white)
  if !is_finite_f64(sc.x) || abs(sc.x) < 0.00000001 { return mat3_invalid() }
  if !is_finite_f64(sc.y) || abs(sc.y) < 0.00000001 { return mat3_invalid() }
  if !is_finite_f64(sc.z) || abs(sc.z) < 0.00000001 { return mat3_invalid() }

  let diag = Mat3 {
    m00: dc.x / sc.x, m01: 0.0, m02: 0.0,
    m10: 0.0, m11: dc.y / sc.y, m12: 0.0,
    m20: 0.0, m21: 0.0, m22: dc.z / sc.z,
    valid: 1,
  }
  let inv_b = mat3_inv(b)
  if !inv_b.valid { return mat3_invalid() }
  return mat3_mul(mat3_mul(inv_b, diag), b)
}

fn rgb_to_xyz_from_xy(xy: f64_buf) -> Mat3 {
  if len(xy) < 8 { return mat3_invalid() }
  for i in irange(0, 8) {
    if !is_finite_f64(xy[i]) { return mat3_invalid() }
  }
  if xy[6] <= 0.0 || xy[7] <= 0.0 || xy[6] + xy[7] >= 1.0 { return mat3_invalid() }

  let bx0 = xy[0]; let by0 = xy[1]; let bz0 = 1.0 - bx0 - by0
  let bx1 = xy[2]; let by1 = xy[3]; let bz1 = 1.0 - bx1 - by1
  let bx2 = xy[4]; let by2 = xy[5]; let bz2 = 1.0 - bx2 - by2
  let unscaled = Mat3 {
    m00: bx0, m01: bx1, m02: bx2,
    m10: by0, m11: by1, m12: by2,
    m20: bz0, m21: bz1, m22: bz2,
    valid: 1,
  }
  let inv_u = mat3_inv(unscaled)
  if !inv_u.valid { return mat3_invalid() }

  let white = rgb3(xy[6] / xy[7], 1.0, (1.0 - xy[6] - xy[7]) / xy[7])
  let sc = mat3_apply(inv_u, white)
  let c0 = bx0 * sc.x; let c1 = bx1 * sc.y; let c2 = bx2 * sc.z
  let c3 = by0 * sc.x; let c4 = by1 * sc.y; let c5 = by2 * sc.z
  let c6 = bz0 * sc.x; let c7 = bz1 * sc.y; let c8 = bz2 * sc.z
  let bdet = c0 * (c4 * c8 - c5 * c7) - c1 * (c3 * c8 - c5 * c6) + c2 * (c3 * c7 - c4 * c6)
  if !is_finite_f64(bdet) || abs(bdet) < 0.00000001 {
    return mat3_invalid()
  }
  return Mat3 {
    m00: c0, m01: c1, m02: c2,
    m10: c3, m11: c4, m12: c5,
    m20: c6, m21: c7, m22: c8,
    valid: 1,
  }
}

fn linear_rgb_to_srgb_from_xy(xy: f64_buf) -> Mat3 {
  let src = rgb_to_xyz_from_xy(xy)
  if !src.valid { return mat3_invalid() }
  mut d65_xy = f64_buf(8)
  d65_xy[0] = 0.64; d65_xy[1] = 0.33
  d65_xy[2] = 0.30; d65_xy[3] = 0.60
  d65_xy[4] = 0.15; d65_xy[5] = 0.06
  d65_xy[6] = 0.3127; d65_xy[7] = 0.3290
  let dst = rgb_to_xyz_from_xy(d65_xy)
  if !dst.valid { return mat3_invalid() }

  let w_src = rgb3(xy[6] / xy[7], 1.0, (1.0 - xy[6] - xy[7]) / xy[7])
  let w_d65 = rgb3(0.3127 / 0.3290, 1.0, (1.0 - 0.3127 - 0.3290) / 0.3290)
  mut adapted = src
  if abs(w_src.x - w_d65.x) > 0.0 || abs(w_src.z - w_d65.z) > 0.0 {
    let ad = bradford_adapt(w_src, w_d65)
    if !ad.valid { return mat3_invalid() }
    adapted = mat3_mul(ad, src)
  }
  let inv_dst = mat3_inv(dst)
  if !inv_dst.valid { return mat3_invalid() }
  return mat3_mul(inv_dst, adapted)
}

fn srgb_eotf(v: num) -> num {
  if !is_finite_f64(v) { return 0.0 }
  mut x = v
  if x < 0.0 { x = 0.0 }
  if x > 1.0 { x = 1.0 }
  if x <= 0.04045 { return x / 12.92 }
  return pow((x + 0.055) / 1.055, 2.4)
}

fn srgb_oetf(v: num) -> num {
  if !is_finite_f64(v) { return 0.0 }
  mut x = v
  if x < 0.0 { x = 0.0 }
  if x > 1.0 { x = 1.0 }
  if x <= 0.0031308 { return 12.92 * x }
  return 1.055 * pow(x, 1.0 / 2.4) - 0.055
}

fn aces_fitted(value: num) -> num {
  if !is_finite_f64(value) { return 0.0 }
  mut x = value
  if x < 0.0 { x = 0.0 }
  mut y = x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14)
  if y < 0.0 { y = 0.0 }
  if y > 1.0 { y = 1.0 }
  return y
}

fn aces_tone_map(v: Rgb3) -> Rgb3 {
  mut r = v.x; mut g = v.y; mut b = v.z
  if !is_finite_f64(r) { r = 0.0 }
  if !is_finite_f64(g) { g = 0.0 }
  if !is_finite_f64(b) { b = 0.0 }
  mut mn = r
  if g < mn { mn = g }
  if b < mn { mn = b }
  if mn < 0.0 {
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b
    if luma > 0.0 && (luma - mn) > 0.00000001 {
      let t = luma / (luma - mn)
      r = luma + (r - luma) * t
      g = luma + (g - luma) * t
      b = luma + (b - luma) * t
    }
    if r < 0.0 { r = 0.0 }
    if g < 0.0 { g = 0.0 }
    if b < 0.0 { b = 0.0 }
  }
  mut norm = r
  if g > norm { norm = g }
  if b > norm { norm = b }
  if norm <= 0.0 { return rgb3(0.0, 0.0, 0.0) }
  let scale = aces_fitted(norm) / norm
  return rgb3(r * scale, g * scale, b * scale)
}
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
// Long-running pure-Rush worker service for Rush Hub (colorimetry + develop HTTP endpoint & telemetry).

fn _wk_parse_int(s: str, fallback: int) -> int {
  let n = len(s)
  if n <= 0 { return fallback }
  mut b = u8_buf(n)
  u8_write_str(b, 0, s)
  mut val = 0
  mut seen = 0
  for i in irange(0, n) {
    let c = b[i]
    if c >= 48 && c <= 57 {
      val = val * 10 + (c - 48)
      seen = 1
    }
  }
  if !seen { return fallback }
  return val
}

fn _wk_append_str(mut b: u8_buf, pos: int, s: str) -> int {
  let n = len(s)
  if n <= 0 { return pos }
  return pos + u8_write_str(b, pos, s)
}

fn _wk_append_int(mut b: u8_buf, pos: int, v: int) -> int {
  return pos + u8_write_int(b, pos, v)
}

fn _wk_send_json(fd: int, body: str) {
  let bl = len(body)
  mut h = u8_buf(512 + bl)
  mut p = 0
  p = _wk_append_str(h, p, "HTTP/1.1 200 OK")
  h[p] = 13; h[p + 1] = 10; p += 2
  p = _wk_append_str(h, p, "Content-Type: application/json")
  h[p] = 13; h[p + 1] = 10; p += 2
  p = _wk_append_str(h, p, "Content-Length: ")
  p = _wk_append_int(h, p, bl)
  h[p] = 13; h[p + 1] = 10; p += 2
  p = _wk_append_str(h, p, "Connection: close")
  h[p] = 13; h[p + 1] = 10; h[p + 1 + 1] = 13
  h[p + 2] = 13; h[p + 3] = 10; p += 4
  p = _wk_append_str(h, p, body)
  mut sent = 0
  while sent < p {
    let w = io_net_write(fd, h, sent, p - sent, 2000)
    if w <= 0 { break }
    sent += w
  }
}

fn run_rrrah_worker() -> int {
  mut port = _wk_parse_int(io_env("PORT"), 9095)
  if port <= 0 { port = 9095 }

  // Verify Rec.2020 -> linear sRGB matrix + 1K develop frame on startup
  mut xy = f64_buf(8)
  xy[0] = 0.708; xy[1] = 0.292
  xy[2] = 0.170; xy[3] = 0.797
  xy[4] = 0.131; xy[5] = 0.046
  xy[6] = 0.3127; xy[7] = 0.3290
  let mat = linear_rgb_to_srgb_from_xy(xy)

  mut src = f64_buf(3072)
  mut dst = f64_buf(3072)
  for k in irange(0, 1024) {
    src[k * 3] = 0.45
    src[k * 3 + 1] = 0.30
    src[k * 3 + 2] = 0.18
  }
  let t0 = clock_ns()
  let processed = develop_buffer(src, dst, 1024, edit_params_default())
  let dt_us = int((clock_ns() - t0) / 1000)

  let dbg = io_env("AIRBUG_DEBUG")
  mut msg = u8_buf(256)
  mut mp = 0
  mp = _wk_append_str(msg, mp, "rrrah_rush_worker ready port=")
  mp = _wk_append_int(msg, mp, port)
  mp = _wk_append_str(msg, mp, " debug=")
  mp = _wk_append_str(msg, mp, dbg)
  mp = _wk_append_str(msg, mp, " mat_valid=")
  mp = _wk_append_int(msg, mp, mat.valid)
  mp = _wk_append_str(msg, mp, " px_1k=")
  mp = _wk_append_int(msg, mp, processed)
  mp = _wk_append_str(msg, mp, " us=")
  mp = _wk_append_int(msg, mp, dt_us)
  msg[mp] = 10; mp += 1
  io_write(1, msg, 0, mp)

  let lfd = io_listen("127.0.0.1", port, 32)
  mut tmp = u8_buf(1024)
  mut jb = u8_buf(256)
  mut jp = 0
  jb[jp] = 123; jp += 1
  jb[jp] = 34; jp += 1; jp = _wk_append_str(jb, jp, "status"); jb[jp] = 34; jp += 1; jb[jp] = 58; jp += 1
  jb[jp] = 34; jp += 1; jp = _wk_append_str(jb, jp, "ok"); jb[jp] = 34; jp += 1; jb[jp] = 44; jp += 1
  jb[jp] = 34; jp += 1; jp = _wk_append_str(jb, jp, "service"); jb[jp] = 34; jp += 1; jb[jp] = 58; jp += 1
  jb[jp] = 34; jp += 1; jp = _wk_append_str(jb, jp, "rrrah_rush_worker"); jb[jp] = 34; jp += 1; jb[jp] = 44; jp += 1
  jb[jp] = 34; jp += 1; jp = _wk_append_str(jb, jp, "pixels"); jb[jp] = 34; jp += 1; jb[jp] = 58; jp += 1
  jp = _wk_append_int(jb, jp, processed)
  jb[jp] = 125; jp += 1
  let json_ok = io_string(jb, 0, jp)

  while 1 {
    if lfd >= 0 {
      let cfd = io_net_accept(lfd, 500)
      if cfd >= 0 {
        io_net_read(cfd, tmp, 0, 1024, 500)
        _wk_send_json(cfd, json_ok)
        io_close(cfd)
      }
    } else {
      io_sleep(500)
    }
  }
  return 0
}

run_rrrah_worker()
