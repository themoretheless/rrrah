//! Fast hex feature codecs, perceptual pHash + RGB histogram extraction, and
//! deterministic internal hashers for deduplication maps.

use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher, Hasher},
};

use rrrah_dedup::{
    gradient::{GradientDescriptor, GradientFeature},
    local::{Feature, FeatureRecipe},
};

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct FastBuildHasher;

#[derive(Debug)]
pub(super) struct FxHasher {
    hash: u64,
}

impl BuildHasher for FastBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FxHasher { hash: 0 }
    }
}

impl FxHasher {
    #[inline]
    fn add_u64(&mut self, word: u64) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut z = self.hash;
        z ^= z >> 32;
        z = z.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        z ^ (z >> 32)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i + 8 <= bytes.len() {
            let mut buf = [0_u8; 8];
            buf.copy_from_slice(&bytes[i..i + 8]);
            self.add_u64(u64::from_ne_bytes(buf));
            i += 8;
        }
        if i < bytes.len() {
            let mut tail = 0_u64;
            for (shift, &b) in bytes[i..].iter().enumerate() {
                tail |= u64::from(b) << (shift * 8);
            }
            self.add_u64(tail);
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_u64(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_u64(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_u64(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_u64(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_u64(i as u64);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add_u64(i as u64);
    }
}

pub(super) type FastHashMap<K, V> = HashMap<K, V, FastBuildHasher>;
pub(super) type FastHashSet<K> = HashSet<K, FastBuildHasher>;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const HEX_DECODE: [u8; 256] = {
    let mut lut = [0xFF_u8; 256];
    let mut i = 0;
    while i < 10 {
        lut[(b'0' as usize) + i] = i as u8;
        i += 1;
    }
    let mut j = 0;
    while j < 6 {
        lut[(b'a' as usize) + j] = (10 + j) as u8;
        lut[(b'A' as usize) + j] = (10 + j) as u8;
        j += 1;
    }
    lut
};
const BYTE_TO_UNIT_F64: [f64; 256] = {
    let mut lut = [0.0_f64; 256];
    let mut i = 0;
    while i < 256 {
        lut[i] = (i as f64) / 255.0;
        i += 1;
    }
    lut
};

#[inline]
fn push_hex_u8(out: &mut Vec<u8>, v: u8) {
    out.push(HEX_LOWER[usize::from(v >> 4)]);
    out.push(HEX_LOWER[usize::from(v & 0x0F)]);
}

#[inline]
fn push_hex_u32(out: &mut Vec<u8>, v: u32) {
    push_hex_u8(out, (v >> 24) as u8);
    push_hex_u8(out, (v >> 16) as u8);
    push_hex_u8(out, (v >> 8) as u8);
    push_hex_u8(out, v as u8);
}

#[inline]
fn push_hex_u64(out: &mut Vec<u8>, v: u64) {
    push_hex_u32(out, (v >> 32) as u32);
    push_hex_u32(out, v as u32);
}

#[inline]
fn parse_hex_u8(b: &[u8]) -> Option<u8> {
    if b.len() < 2 {
        return None;
    }
    let hi = HEX_DECODE[usize::from(b[0])];
    let lo = HEX_DECODE[usize::from(b[1])];
    if (hi | lo) >= 16 {
        return None;
    }
    Some((hi << 4) | lo)
}

#[inline]
fn parse_hex_u32(b: &[u8]) -> Option<u32> {
    if b.len() < 8 {
        return None;
    }
    let mut acc = 0_u32;
    for &byte in &b[..8] {
        let nib = HEX_DECODE[usize::from(byte)];
        if nib >= 16 {
            return None;
        }
        acc = (acc << 4) | u32::from(nib);
    }
    Some(acc)
}

#[inline]
fn parse_hex_u64(b: &[u8]) -> Option<u64> {
    if b.len() < 16 {
        return None;
    }
    let mut acc = 0_u64;
    for &byte in &b[..16] {
        let nib = HEX_DECODE[usize::from(byte)];
        if nib >= 16 {
            return None;
        }
        acc = (acc << 4) | u64::from(nib);
    }
    Some(acc)
}

#[inline]
fn ascii_hex_into_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_default()
}

/// Compact hex encoding: per feature `[x_f32:8][y_f32:8][desc:4*16][qturns:12*16]` (272 chars).
#[must_use]
pub fn encode_local_features(features: &[Feature]) -> String {
    let mut out = Vec::with_capacity(features.len() * 272);
    for feat in features {
        push_hex_u32(&mut out, (feat.position[0] as f32).to_bits());
        push_hex_u32(&mut out, (feat.position[1] as f32).to_bits());
        for word in feat.descriptor {
            push_hex_u64(&mut out, word);
        }
        for qt in feat.quarter_turns {
            for word in qt {
                push_hex_u64(&mut out, word);
            }
        }
    }
    ascii_hex_into_string(out)
}

#[must_use]
pub fn decode_local_features(text: &str) -> Option<Vec<Feature>> {
    decode_features_with_recipe(text, FeatureRecipe::OrientedScaleBriefV1)
}

#[must_use]
pub fn decode_rank_features(text: &str) -> Option<Vec<Feature>> {
    decode_features_with_recipe(text, FeatureRecipe::RankOrientedScaleBriefV1)
}

fn decode_features_with_recipe(text: &str, recipe: FeatureRecipe) -> Option<Vec<Feature>> {
    const CHUNK: usize = 272;
    let bytes = text.as_bytes();
    if bytes.len() % CHUNK != 0 {
        return None;
    }
    let count = bytes.len() / CHUNK;
    let mut out = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(CHUNK) {
        let x_bits = parse_hex_u32(&chunk[0..8])?;
        let y_bits = parse_hex_u32(&chunk[8..16])?;
        let mut descriptor = [0_u64; 4];
        for (wi, word) in descriptor.iter_mut().enumerate() {
            let off = 16 + wi * 16;
            *word = parse_hex_u64(&chunk[off..off + 16])?;
        }
        let mut quarter_turns = [[0_u64; 4]; 3];
        for (qi, qt) in quarter_turns.iter_mut().enumerate() {
            for (wi, word) in qt.iter_mut().enumerate() {
                let off = 80 + (qi * 4 + wi) * 16;
                *word = parse_hex_u64(&chunk[off..off + 16])?;
            }
        }
        out.push(Feature {
            recipe,
            position: [
                f64::from(f32::from_bits(x_bits)),
                f64::from(f32::from_bits(y_bits)),
            ],
            descriptor,
            quarter_turns,
        });
    }
    Some(out)
}

#[must_use]
pub fn encode_variants(variants: &[[u64; 4]; 8]) -> String {
    let mut out = Vec::with_capacity(8 * 4 * 16);
    for variant in variants {
        for word in variant {
            push_hex_u64(&mut out, *word);
        }
    }
    ascii_hex_into_string(out)
}

#[must_use]
pub fn decode_variants(text: &str) -> Option<[[u64; 4]; 8]> {
    let bytes = text.as_bytes();
    if bytes.len() != 8 * 4 * 16 {
        return None;
    }
    let mut out = [[0_u64; 4]; 8];
    for (vi, variant) in out.iter_mut().enumerate() {
        for (wi, word) in variant.iter_mut().enumerate() {
            let offset = (vi * 4 + wi) * 16;
            *word = parse_hex_u64(&bytes[offset..offset + 16])?;
        }
    }
    Some(out)
}

/// Compact hex encoding for 128-D normalized gradient descriptors (`u8`-quantized):
/// per feature `[x_f32:8hex][y_f32:8hex][128 bins * 2hex]` = 272 chars.
#[must_use]
pub fn encode_gradient_features(features: &[GradientFeature]) -> String {
    let mut out = Vec::with_capacity(features.len() * 272);
    for feat in features {
        push_hex_u32(&mut out, (feat.position[0] as f32).to_bits());
        push_hex_u32(&mut out, (feat.position[1] as f32).to_bits());
        for &bin in &feat.descriptor.0 {
            let q = (bin.clamp(0.0, 1.0) * 255.0).round() as u8;
            push_hex_u8(&mut out, q);
        }
    }
    ascii_hex_into_string(out)
}

#[must_use]
pub fn decode_gradient_features(text: &str) -> Option<Vec<GradientFeature>> {
    const CHUNK: usize = 272;
    let bytes = text.as_bytes();
    if bytes.len() % CHUNK != 0 {
        return None;
    }
    let count = bytes.len() / CHUNK;
    let mut out = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(CHUNK) {
        let x_bits = parse_hex_u32(&chunk[0..8])?;
        let y_bits = parse_hex_u32(&chunk[8..16])?;
        let mut bins = [0.0_f64; 128];
        let mut norm_sq = 0.0_f64;
        for (bi, bin) in bins.iter_mut().enumerate() {
            let off = 16 + bi * 2;
            let byte = parse_hex_u8(&chunk[off..off + 2])?;
            let val = BYTE_TO_UNIT_F64[usize::from(byte)];
            *bin = val;
            norm_sq += val * val;
        }
        let norm = norm_sq.sqrt();
        if !norm.is_finite() || norm <= 1e-12 {
            continue;
        }
        let inv_norm = 1.0 / norm;
        for bin in &mut bins {
            *bin *= inv_norm;
        }
        out.push(GradientFeature {
            position: [
                f64::from(f32::from_bits(x_bits)),
                f64::from(f32::from_bits(y_bits)),
            ],
            descriptor: GradientDescriptor(bins),
        });
    }
    Some(out)
}

#[must_use]
pub fn compute_phash_and_color_sig(width: u32, height: u32, rgba: &[u8]) -> ([u64; 8], [u8; 24]) {
    let pixel_count = (width as usize).saturating_mul(height as usize);
    if width == 0 || height == 0 || rgba.len() < pixel_count.saturating_mul(4) {
        return ([0; 8], [0; 24]);
    }

    // 24-bin normalized RGB color histogram (8 equal bins per R/G/B channel).
    let mut hist = [[0u64; 8]; 3];
    for chunk in rgba[..pixel_count * 4].chunks_exact(4) {
        hist[0][(chunk[0] >> 5) as usize] += 1;
        hist[1][(chunk[1] >> 5) as usize] += 1;
        hist[2][(chunk[2] >> 5) as usize] += 1;
    }
    let mut color_sig = [0u8; 24];
    let denom = (pixel_count as u64).max(1);
    for ch in 0..3 {
        for bin in 0..8 {
            color_sig[ch * 8 + bin] = ((hist[ch][bin] * 255 + denom / 2) / denom).min(255) as u8;
        }
    }

    // Resample image into 32x32 ITU-R BT.709 luma grid for 2D DCT-II pHash.
    const N: usize = 32;
    let mut luma = [[0.0_f64; N]; N];
    let w = width as usize;
    let h = height as usize;
    for y in 0..N {
        let y0 = y * h / N;
        let y1 = ((y + 1) * h / N).max(y0 + 1).min(h);
        for x in 0..N {
            let x0 = x * w / N;
            let x1 = ((x + 1) * w / N).max(x0 + 1).min(w);
            let mut sum = 0.0_f64;
            let mut cnt = 0usize;
            for sy in y0..y1 {
                let row_off = sy * w * 4;
                for sx in x0..x1 {
                    let off = row_off + sx * 4;
                    let r = f64::from(rgba[off]);
                    let g = f64::from(rgba[off + 1]);
                    let b = f64::from(rgba[off + 2]);
                    sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    cnt += 1;
                }
            }
            luma[y][x] = sum / (cnt.max(1) as f64);
        }
    }

    let mut cos_table = [[0.0_f64; N]; 8];
    let pi_over_2n = std::f64::consts::PI / (2.0 * N as f64);
    for (u, row) in cos_table.iter_mut().enumerate() {
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = ((2 * x + 1) as f64 * (u as f64) * pi_over_2n).cos();
        }
    }

    let mut row_dct = [[0.0_f64; 8]; N];
    for (y, row_out) in row_dct.iter_mut().enumerate() {
        for (u, slot) in row_out.iter_mut().enumerate() {
            let mut acc = 0.0_f64;
            for x in 0..N {
                acc += luma[y][x] * cos_table[u][x];
            }
            *slot = acc;
        }
    }

    let mut base_dct = [[0.0_f64; 8]; 8];
    for (v, dct_row) in base_dct.iter_mut().enumerate() {
        for (u, slot) in dct_row.iter_mut().enumerate() {
            let mut acc = 0.0_f64;
            for y in 0..N {
                acc += row_dct[y][u] * cos_table[v][y];
            }
            *slot = acc;
        }
    }

    let mut variants = [0u64; 8];
    for (variant_idx, out_hash) in variants.iter_mut().enumerate() {
        let mut dct = [[0.0_f64; 8]; 8];
        let mut ac = [0.0_f64; 63];
        let mut ac_len = 0usize;
        for (v, dct_row) in dct.iter_mut().enumerate() {
            let sv = if v & 1 == 0 { 1.0 } else { -1.0 };
            for (u, slot) in dct_row.iter_mut().enumerate() {
                let su = if u & 1 == 0 { 1.0 } else { -1.0 };
                let coeff = match variant_idx {
                    0 => base_dct[v][u],
                    1 => sv * base_dct[u][v],
                    2 => su * sv * base_dct[v][u],
                    3 => su * base_dct[u][v],
                    4 => su * base_dct[v][u],
                    5 => su * sv * base_dct[u][v],
                    6 => sv * base_dct[v][u],
                    _ => base_dct[u][v],
                };
                *slot = coeff;
                if u != 0 || v != 0 {
                    ac[ac_len] = coeff;
                    ac_len += 1;
                }
            }
        }
        ac.sort_unstable_by(f64::total_cmp);
        let min_ac = ac[0];
        let max_ac = ac[62];
        if (max_ac - min_ac).abs() <= 1e-6 {
            *out_hash = 0;
            continue;
        }
        let median = ac[31];
        let mut bits = 0u64;
        for (v, dct_row) in dct.iter().enumerate() {
            for (u, &coeff) in dct_row.iter().enumerate() {
                if (u != 0 || v != 0) && coeff > median {
                    bits |= 1u64 << (v * 8 + u);
                }
            }
        }
        *out_hash = bits;
    }

    (variants, color_sig)
}

pub(super) fn encode_phash_variants(variants: &[u64; 8]) -> String {
    let mut out = Vec::with_capacity(128);
    for w in variants {
        push_hex_u64(&mut out, *w);
    }
    ascii_hex_into_string(out)
}

pub(super) fn decode_phash_variants(text: &str) -> Option<[u64; 8]> {
    let bytes = text.as_bytes();
    if bytes.len() != 128 {
        return None;
    }
    let mut out = [0u64; 8];
    for (i, w) in out.iter_mut().enumerate() {
        *w = parse_hex_u64(&bytes[i * 16..i * 16 + 16])?;
    }
    Some(out)
}

pub(super) fn encode_color_sig(sig: &[u8; 24]) -> String {
    let mut out = Vec::with_capacity(48);
    for b in sig {
        push_hex_u8(&mut out, *b);
    }
    ascii_hex_into_string(out)
}

pub(super) fn decode_color_sig(text: &str) -> Option<[u8; 24]> {
    let bytes = text.as_bytes();
    if bytes.len() != 48 {
        return None;
    }
    let mut out = [0u8; 24];
    for (i, b) in out.iter_mut().enumerate() {
        *b = parse_hex_u8(&bytes[i * 2..i * 2 + 2])?;
    }
    Some(out)
}
