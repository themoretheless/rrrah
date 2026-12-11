use crate::{
    DecodeRequest,
    raster::{MAX_RASTER_BYTES, RasterDecodeError},
};
use rrrah_core::{DecodedRaster, RasterColorSpace, RasterPixels};
use std::{collections::HashMap, sync::Arc};
fn invalid(s: &'static str) -> RasterDecodeError {
    RasterDecodeError::InvalidXpm(s)
}
fn color(s: &str) -> Result<[u16; 4], RasterDecodeError> {
    if s.eq_ignore_ascii_case("None") {
        return Ok([0; 4]);
    }
    if let Some(hex) = s.strip_prefix('#') {
        if !matches!(hex.len(), 3 | 6 | 9 | 12) {
            return Err(invalid("invalid hex color"));
        }
        let n = hex.len() / 3;
        let max = (1u32 << (n * 4)) - 1;
        let mut rgb = [0, 0, 0, 65535];
        for i in 0..3 {
            let value = u32::from_str_radix(&hex[i * n..(i + 1) * n], 16)
                .map_err(|_| invalid("invalid hex component"))?;
            rgb[i] = ((value * 65535 + max / 2) / max) as u16;
        }
        return Ok(rgb);
    }
    let rgb = match s.to_ascii_lowercase().as_str() {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "green" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "cyan" => [0, 255, 255],
        "magenta" => [255, 0, 255],
        _ => return Err(invalid("unsupported named color")),
    };
    Ok([rgb[0] * 257, rgb[1] * 257, rgb[2] * 257, 65535])
}
fn parse_header_numbers(header: &str) -> Result<(u32, u32, usize, usize), RasterDecodeError> {
    let mut words = header.split_ascii_whitespace();
    let mut number = || {
        words
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| *v > 0)
            .ok_or_else(|| invalid("invalid values"))
    };
    let width = number()?;
    let height = number()?;
    let colors = number()? as usize;
    let cpp = number()? as usize;
    if u64::from(width) * u64::from(height) > MAX_RASTER_BYTES / 8 || colors > 65536 || cpp > 64 {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    Ok((width, height, colors, cpp))
}

type XpmStrings<'a> = (u32, u32, usize, usize, Vec<std::borrow::Cow<'a, str>>);

fn strings<'a>(text: &'a str, request: &DecodeRequest) -> Result<XpmStrings<'a>, RasterDecodeError> {
    if let Some(rest) = text
        .strip_prefix("! XPM2\n")
        .or_else(|| text.strip_prefix("! XPM2\r\n"))
    {
        let mut iter = rest.lines();
        let header = iter.next().ok_or_else(|| invalid("missing values"))?;
        let (width, height, colors, cpp) = parse_header_numbers(header)?;
        let needed = colors
            .checked_add(height as usize)
            .ok_or(RasterDecodeError::OutputTooLarge)?;
        let mut out = Vec::new();
        // Reserve at most what this many source bytes could hold: one string needs
        // at least two bytes, so a header alone must not demand a huge allocation.
        out.try_reserve_exact(needed.min(rest.len()))
            .map_err(|_| RasterDecodeError::OutputTooLarge)?;
        for (idx, line) in iter.take(needed).enumerate() {
            if idx % 1024 == 0 {
                request.check_cancelled()?;
            }
            out.push(std::borrow::Cow::Borrowed(line));
        }
        if out.len() < needed {
            return Err(invalid("truncated palette or rows"));
        }
        return Ok((width, height, colors, cpp, out));
    }
    if !text.starts_with("/* XPM */") {
        return Err(invalid("missing XPM signature"));
    }
    let mut values: Vec<std::borrow::Cow<'a, str>> = Vec::new();
    let mut expected_total: Option<(u32, u32, usize, usize, usize)> = None;
    let b = text.as_bytes();
    let mut i = 0;
    let mut last_cancel_at = 0;
    while i < b.len() {
        if i - last_cancel_at >= 65536 {
            request.check_cancelled()?;
            last_cancel_at = i;
        }
        if b[i..].starts_with(b"/*") {
            let end = text[i + 2..]
                .find("*/")
                .ok_or_else(|| invalid("unterminated comment"))?;
            i += end + 4;
            continue;
        }
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        i += 1;
        let start = i;
        let mut has_escape = false;
        let mut value = Vec::new();
        loop {
            let c = *b.get(i).ok_or_else(|| invalid("unterminated string"))?;
            if c == b'"' {
                i += 1;
                break;
            }
            if c == b'\\' {
                if !has_escape {
                    has_escape = true;
                    value.extend_from_slice(&b[start..i]);
                }
                i += 1;
                let esc = *b.get(i).ok_or_else(|| invalid("unterminated escape"))?;
                i += 1;
                if !matches!(esc, b'\\' | b'"') {
                    return Err(invalid("unsupported C escape"));
                }
                value.push(esc);
            } else {
                if has_escape {
                    value.push(c);
                }
                i += 1;
            }
        }
        let parsed = if has_escape {
            std::borrow::Cow::Owned(String::from_utf8(value).map_err(|_| invalid("invalid string"))?)
        } else {
            std::borrow::Cow::Borrowed(&text[start..i - 1])
        };
        if let Some((_, _, _, _, limit)) = expected_total {
            if values.len() < limit {
                values.push(parsed);
            }
        } else {
            let (width, height, colors, cpp) = parse_header_numbers(&parsed)?;
            let needed = colors
                .checked_add(height as usize)
                .ok_or(RasterDecodeError::OutputTooLarge)?;
            // Same bound as the XPM2 path: the untrusted header cannot ask for a
            // reservation larger than the source that still has to provide the entries.
            values
                .try_reserve_exact(needed.min(text.len()))
                .map_err(|_| RasterDecodeError::OutputTooLarge)?;
            expected_total = Some((width, height, colors, cpp, needed));
        }
    }
    let (width, height, colors, cpp, needed) = expected_total.ok_or_else(|| invalid("missing values"))?;
    if values.len() < needed {
        return Err(invalid("truncated palette or rows"));
    }
    Ok((width, height, colors, cpp, values))
}
pub(crate) fn decode(bytes: &[u8], request: &DecodeRequest) -> Result<DecodedRaster, RasterDecodeError> {
    request.check_cancelled()?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err(RasterDecodeError::OutputTooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("non-UTF8 source"))?;
    if !text.is_ascii() {
        return Err(invalid("non-ASCII source"));
    }
    let (width, height, colors, cpp, lines) = strings(text, request)?;
    let mut wide = false;
    let mut palette = HashMap::with_capacity(colors.min(1024));
    for line in &lines[..colors] {
        let key = line.get(..cpp).ok_or_else(|| invalid("short palette key"))?;
        let mut parts = line[cpp..].split_ascii_whitespace();
        let mut value = None;
        while let Some(part) = parts.next() {
            if part == "c" {
                value = parts.next();
                break;
            }
        }
        let value = value.ok_or_else(|| invalid("missing color visual"))?;
        wide |= value.starts_with('#') && value.len() > 7;
        let rgba = color(value)?;
        if palette.insert(key, rgba).is_some() {
            return Err(invalid("duplicate palette key"));
        }
    }
    let sample_count = width as usize * height as usize * 4;
    let out_bytes = (sample_count * if wide { 2 } else { 1 }) as u64;
    let reservation = request
        .memory_budget
        .as_ref()
        .map(|b| b.try_reserve(out_bytes))
        .transpose()
        .map_err(crate::DecodeError::from)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(sample_count)
        .map_err(|_| RasterDecodeError::OutputTooLarge)?;
    for row in &lines[colors..colors + height as usize] {
        request.check_cancelled()?;
        if row.len() != width as usize * cpp {
            return Err(invalid("row length mismatch"));
        }
        for key in row.as_bytes().chunks_exact(cpp) {
            let key = std::str::from_utf8(key).unwrap();
            pixels.extend(*palette.get(key).ok_or_else(|| invalid("unknown pixel key"))?);
        }
    }
    let raster_pixels = if wide {
        let storage = match reservation {
            Some(res) => res.try_adopt(pixels).map_err(crate::DecodeError::from)?.into(),
            None => Arc::new(pixels).into(),
        };
        RasterPixels::Rgba16(storage)
    } else {
        let mut narrow = Vec::new();
        narrow
            .try_reserve_exact(sample_count)
            .map_err(|_| RasterDecodeError::OutputTooLarge)?;
        narrow.extend(pixels.into_iter().map(|v| (v / 257) as u8));
        let storage = match reservation {
            Some(res) => res.try_adopt(narrow).map_err(crate::DecodeError::from)?.into(),
            None => Arc::new(narrow).into(),
        };
        RasterPixels::Rgba8(storage)
    };
    Ok(DecodedRaster::new(
        width,
        height,
        raster_pixels,
        RasterColorSpace::AssumedSrgb,
    )?)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xpm2_multichar_transparency() {
        let f = decode(
            b"! XPM2\n2 1 2 2\naa c #123\n.. c None\naa..\n",
            &DecodeRequest::new("unused"),
        )
        .unwrap();
        let RasterPixels::Rgba8(p) = f.pixels() else {
            panic!()
        };
        assert_eq!(&p[..], [17, 34, 51, 255, 0, 0, 0, 0]);
    }
    #[test]
    fn malformed_palette_rows_and_colors() {
        for b in [
            "! XPM2\n1 1 1 1\na c #xyz\na\n",
            "! XPM2\n1 1 1 1\na c red\nb\n",
            "! XPM2\n1 1 2 1\na c red\na c blue\na\n",
        ] {
            assert!(decode(b.as_bytes(), &DecodeRequest::new("unused")).is_err());
        }
    }
    #[test]
    fn sixteen_bit_palette_preserves_adjacent_samples_and_transparency() {
        let f = decode(
            b"! XPM2\n3 1 3 1\na c #800080008000\nb c #800180008000\n. c None\nab.\n",
            &DecodeRequest::new("unused"),
        )
        .unwrap();
        let RasterPixels::Rgba16(p) = f.pixels() else {
            panic!()
        };
        assert_eq!(
            &p[..],
            [32768, 32768, 32768, 65535, 32769, 32768, 32768, 65535, 0, 0, 0, 0]
        );
        let prepared = crate::prepare_raster_for_display(&f).unwrap();
        let RasterPixels::Rgba32Float(linear) = prepared.pixels() else {
            panic!()
        };
        assert!(linear[4] > linear[0]);
        assert_eq!(linear[11], 0.0);
    }
    #[test]
    fn twelve_bit_palette_scales_to_full_sixteen_bit_range() {
        assert_eq!(color("#fff800001").unwrap(), [65535, 32776, 16, 65535]);
    }
}
