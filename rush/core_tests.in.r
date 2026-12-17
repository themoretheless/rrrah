// Unit tests for Rush port of rrrah-color & rrrah-develop (matched against Rust 1e-12 references).

[group("rrrah_color")]
[test(owner="color", layer="core", severity="critical")]
fn rec2020_and_p3_matrices_match_reference(mut s: AbSuite) {
  mut rec = f64_buf(8)
  rec[0] = 0.708; rec[1] = 0.292
  rec[2] = 0.170; rec[3] = 0.797
  rec[4] = 0.131; rec[5] = 0.046
  rec[6] = 0.3127; rec[7] = 0.3290
  let m_rec = linear_rgb_to_srgb_from_xy(rec)
  ab_ok(s, "rec2020_valid", m_rec.valid)
  ab_approx(s, "rec2020_m00", m_rec.m00, 1.6604910021084345, 0.0, 0.000000000001)
  ab_approx(s, "rec2020_m10", m_rec.m10, -0.12455047452159074, 0.0, 0.000000000001)
  ab_approx(s, "rec2020_m20", m_rec.m20, -0.018150763354905303, 0.0, 0.000000000001)
  let neu_rec = mat3_apply(m_rec, rgb3(1.0, 1.0, 1.0))
  ab_approx(s, "rec2020_neutral_r", neu_rec.x, 1.0, 0.0, 0.000000000001)
  ab_approx(s, "rec2020_neutral_g", neu_rec.y, 1.0, 0.0, 0.000000000001)
  ab_approx(s, "rec2020_neutral_b", neu_rec.z, 1.0, 0.0, 0.000000000001)

  mut p3 = f64_buf(8)
  p3[0] = 0.680; p3[1] = 0.320
  p3[2] = 0.265; p3[3] = 0.690
  p3[4] = 0.150; p3[5] = 0.060
  p3[6] = 0.3127; p3[7] = 0.3290
  let m_p3 = linear_rgb_to_srgb_from_xy(p3)
  ab_ok(s, "p3_valid", m_p3.valid)
  ab_approx(s, "p3_m00", m_p3.m00, 1.2249401762805596, 0.0, 0.000000000001)
  ab_approx(s, "p3_m10", m_p3.m10, -0.04205695470968818, 0.0, 0.000000000001)
  ab_approx(s, "p3_m20", m_p3.m20, -0.019637554590334436, 0.0, 0.000000000001)
}

[test(owner="color", layer="core")]
fn mat3_inv_and_srgb_round_trip(mut s: AbSuite) {
  let b = mat3_bradford()
  let inv_b = mat3_inv(b)
  ab_ok(s, "bradford_inv_valid", inv_b.valid)
  let id = mat3_mul(b, inv_b)
  ab_approx(s, "id00", id.m00, 1.0, 0.0, 0.000000000001)
  ab_approx(s, "id01", id.m01, 0.0, 0.0, 0.000000000001)
  ab_approx(s, "id11", id.m11, 1.0, 0.0, 0.000000000001)

  let lin = srgb_eotf(0.5)
  let rt = srgb_oetf(lin)
  ab_approx(s, "srgb_rt", rt, 0.5, 0.0, 0.000000000001)
}

[group("rrrah_develop")]
[test(owner="develop", layer="pipeline")]
fn develop_buffer_transforms_pixels(mut s: AbSuite) {
  let exp1 = apply_exposure(rgb3(0.25, 0.125, 0.5), 1.0)
  ab_approx(s, "exp_r", exp1.x, 0.5, 0.0, 0.0000000001)
  ab_approx(s, "exp_g", exp1.y, 0.25, 0.0, 0.0000000001)

  let desat = apply_saturation(rgb3(1.0, 0.0, 0.0), 0.0)
  ab_approx(s, "desat_r", desat.x, 0.2126, 0.0, 0.0000001)
  ab_approx(s, "desat_g", desat.y, 0.2126, 0.0, 0.0000001)

  mut src = f64_buf(24)
  mut dst = f64_buf(24)
  for k in irange(0, 8) {
    src[k * 3] = 0.35
    src[k * 3 + 1] = 0.22
    src[k * 3 + 2] = 0.12
  }
  let cnt = develop_buffer(src, dst, 8, EditParams { exposure_stops: 0.5, contrast: 1.1, saturation: 1.05 })
  ab_eq(s, "developed_count", cnt, 8)
  ab_ok(s, "dst_r_in_gamut", dst[0] > 0.0 && dst[0] <= 1.0)
  ab_ok(s, "dst_ordered", dst[0] > dst[1] && dst[1] > dst[2])
}
