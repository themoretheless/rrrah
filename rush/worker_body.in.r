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
