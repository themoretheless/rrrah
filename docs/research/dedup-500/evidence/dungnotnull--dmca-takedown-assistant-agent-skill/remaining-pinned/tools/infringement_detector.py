# -*- coding: utf-8 -*-
"""infringement_detector.py

Perceptual + exact-hash infringement detection for copyrighted assets.

Implemented hashes (all 64-bit unless noted):
    * pHash  - DCT-based perceptual hash (resists compression, scaling)
    * dHash  - difference / gradient hash (resists brightness/gamma shifts)
    * aHash  - average hash (fast, coarse)
    * sha256 - cryptographic exact-match hash (for byte-identical copies)

Match scoring uses Hamming distance for perceptual hashes and direct equality
for the SHA256 hash, then converts to a confidence percentage that feeds the
core-analysis scorecard and the advisor's verdict.

The detector is deterministic, side-effect free, and unit-testable offline.
Image decoding uses Pillow when available; tests can feed numpy arrays
directly via :func:`hash_array` to avoid filesystem dependencies.
"""
from __future__ import annotations

import hashlib
import io
import math
from dataclasses import dataclass, field
from typing import Dict, List, Optional, Tuple, Union

try:
    import numpy as np
except ImportError as _e:  # pragma: no cover
    raise ImportError("infringement_detector requires numpy: pip install numpy") from _e

try:
    from PIL import Image
    _HAS_PIL = True
except ImportError:  # pragma: no cover
    _HAS_PIL = False

try:
    from config.dmca_config import DetectionThresholds
except ImportError:  # pragma: no cover
    import sys
    from pathlib import Path
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    from config.dmca_config import DetectionThresholds


ArrayLike = Union["np.ndarray", "Image.Image", str, bytes]


@dataclass
class HashResult:
    phash: int
    dhash: int
    ahash: int
    sha256: str
    width: int
    height: int
    source: str            # the path/URL/label the hash was computed from

    def to_dict(self) -> Dict[str, object]:
        return {
            "phash": format(self.phash, "016x"),
            "dhash": format(self.dhash, "016x"),
            "ahash": format(self.ahash, "016x"),
            "sha256": self.sha256,
            "width": self.width,
            "height": self.height,
            "source": self.source,
        }


@dataclass
class MatchResult:
    query_source: str
    candidate_source: str
    phash_distance: int
    dhash_distance: int
    ahash_distance: int
    sha256_exact: bool
    confidence_pct: float
    matched: bool
    method: str
    limitations: List[str] = field(default_factory=list)

    def to_dict(self) -> Dict[str, object]:
        return {
            "query_source": self.query_source,
            "candidate_source": self.candidate_source,
            "phash_distance": self.phash_distance,
            "dhash_distance": self.dhash_distance,
            "ahash_distance": self.ahash_distance,
            "sha256_exact": self.sha256_exact,
            "confidence_pct": round(self.confidence_pct, 2),
            "matched": self.matched,
            "method": self.method,
            "limitations": list(self.limitations),
        }


# ---------------------------------------------------------------------------
# Image loading
# ---------------------------------------------------------------------------
def _to_gray_array(img: ArrayLike) -> "np.ndarray":
    """Return a 2-D uint8 numpy array (grayscale) for the given input.

    Accepts:
      * numpy array (any shape; converted to uint8 grayscale)
      * PIL.Image.Image
      * filesystem path (str / Path) - requires Pillow
      * bytes of an encoded image - requires Pillow
    """
    if isinstance(img, np.ndarray):
        arr = img
        if arr.ndim == 3:
            if arr.shape[2] == 4:
                arr = arr[..., :3]
            # ITU-R BT.601 luma weights.
            arr = (0.299 * arr[..., 0] + 0.587 * arr[..., 1] + 0.114 * arr[..., 2])
        arr = arr.astype(np.uint8)
        if arr.ndim != 2:
            raise ValueError("numpy array must be 2-D after grayscale conversion")
        return arr

    if _HAS_PIL and isinstance(img, Image.Image):
        return np.asarray(img.convert("L"), dtype=np.uint8)

    if isinstance(img, (bytes, bytearray)):
        if not _HAS_PIL:
            raise ImportError("decoding image bytes requires Pillow: pip install pillow")
        return np.asarray(Image.open(io.BytesIO(img)).convert("L"), dtype=np.uint8)

    if isinstance(img, str) or hasattr(img, "__fspath__"):
        if not _HAS_PIL:
            raise ImportError("loading image files requires Pillow: pip install pillow")
        return np.asarray(Image.open(str(img)).convert("L"), dtype=np.uint8)

    raise TypeError("unsupported image input type: %r" % (type(img),))


def _resize(arr: "np.ndarray", size: int = 8) -> "np.ndarray":
    """Resize a grayscale array to (size x size) using area-averaging.

    Pure-numpy area resize: block-average the source array into a size x size
    grid. This avoids PIL/resize dependencies for the hash step and is
    deterministic across platforms.
    """
    h, w = arr.shape
    if h == 0 or w == 0:
        raise ValueError("empty image array")
    if h == size and w == size:
        return arr.astype(np.float64)
    # Compute integer block boundaries.
    y_edges = np.linspace(0, h, size + 1).astype(int)
    x_edges = np.linspace(0, w, size + 1).astype(int)
    out = np.zeros((size, size), dtype=np.float64)
    f = arr.astype(np.float64)
    for i in range(size):
        y0, y1 = y_edges[i], y_edges[i + 1]
        if y1 <= y0:
            y1 = y0 + 1
        for j in range(size):
            x0, x1 = x_edges[j], x_edges[j + 1]
            if x1 <= x0:
                x1 = x0 + 1
            block = f[y0:y1, x0:x1]
            out[i, j] = block.mean()
    return out


# ---------------------------------------------------------------------------
# Perceptual hash primitives
# ---------------------------------------------------------------------------
def ahash(arr: "np.ndarray", size: int = 8) -> int:
    small = _resize(arr, size)
    mean = small.mean()
    bits = (small > mean).flatten()
    return _bits_to_int(bits)


def dhash(arr: "np.ndarray", size: int = 9) -> int:
    """Difference hash: compare adjacent pixels left-to-right."""
    small = _resize(arr, size).astype(np.float64)
    diff = small[:, 1:] > small[:, :-1]
    bits = diff.flatten()
    return _bits_to_int(bits)


def phash(arr: "np.ndarray", hash_size: int = 8, highfreq_factor: int = 4) -> int:
    """DCT-based perceptual hash.

    Resizes to (hash_size*highfreq_factor)^2, applies an 8x8 (or N x N) DCT,
    keeps the top-left hash_size x hash_size low-frequency coefficients
    (excluding the DC term), and thresholds against the median.
    """
    img_size = hash_size * highfreq_factor
    small = _resize(arr, img_size)
    dct = _dct2(small)
    dct_low = dct[:hash_size, :hash_size]
    # Exclude DC term (top-left) from the median to avoid bias.
    flat = dct_low.flatten()
    median = np.median(flat[1:])
    bits = (dct_low > median).flatten()
    # Force the DC bit to 0 so it does not affect the hash.
    bits[0] = False
    return _bits_to_int(bits)


def _dct1(x: "np.ndarray") -> "np.ndarray":
    """Type-II 1-D DCT along the last axis, pure numpy."""
    N = x.shape[-1]
    n = np.arange(N)
    k = n.reshape(-1, 1)
    M = np.cos(np.pi * (2 * n + 1) * k / (2 * N)) * np.sqrt(2.0 / N)
    M[0, :] *= 1.0 / math.sqrt(2)
    return x @ M.T


def _dct2(x: "np.ndarray") -> "np.ndarray":
    return _dct1(_dct1(x.T).T)


def _bits_to_int(bits: "np.ndarray") -> int:
    val = 0
    for b in bits:
        val = (val << 1) | int(bool(b))
    return val


def hamming(a: int, b: int, bits: int = 64) -> int:
    return bin((a ^ b) & ((1 << bits) - 1)).count("1")


# ---------------------------------------------------------------------------
# Composite hashing
# ---------------------------------------------------------------------------
def hash_array(arr_or_image: ArrayLike, source_label: str = "") -> HashResult:
    arr = _to_gray_array(arr_or_image)
    h, w = arr.shape
    return HashResult(
        phash=phash(arr),
        dhash=dhash(arr),
        ahash=ahash(arr),
        sha256=hashlib.sha256(arr.tobytes()).hexdigest(),
        width=w,
        height=h,
        source=source_label or "array",
    )


def hash_file(path: str, source_label: Optional[str] = None) -> HashResult:
    if not _HAS_PIL:
        raise ImportError("hash_file requires Pillow: pip install pillow")
    return hash_array(path, source_label or str(path))


def hash_bytes(data: bytes, source_label: str = "bytes") -> HashResult:
    return hash_array(data, source_label)


# ---------------------------------------------------------------------------
# Matching
# ---------------------------------------------------------------------------
def _confidence(sha_exact: bool, pd: int, dd: int, ad: int,
                thresholds: DetectionThresholds) -> float:
    if sha_exact:
        return 100.0
    # Convert each Hamming distance (0..64) to a 0..1 similarity.
    p_sim = 1.0 - min(pd, 64) / 64.0
    d_sim = 1.0 - min(dd, 64) / 64.0
    a_sim = 1.0 - min(ad, 64) / 64.0
    # pHash is the most reliable; weight accordingly.
    score = 0.5 * p_sim + 0.3 * d_sim + 0.2 * a_sim
    return round(score * 100.0, 2)


def match(query: HashResult, candidate: HashResult,
          thresholds: Optional[DetectionThresholds] = None) -> MatchResult:
    thresholds = thresholds or DetectionThresholds()
    pd = hamming(query.phash, candidate.phash)
    dd = hamming(query.dhash, candidate.dhash)
    ad = hamming(query.ahash, candidate.ahash)
    sha_exact = thresholds.exact_sha256_match and query.sha256 == candidate.sha256

    conf = _confidence(sha_exact, pd, dd, ad, thresholds)

    matched = sha_exact or (
        pd <= thresholds.phash_match_distance
        and dd <= thresholds.dhash_match_distance
        and ad <= thresholds.ahash_match_distance
    )
    if matched and conf < thresholds.min_confidence_pct and not sha_exact:
        matched = False

    method = "sha256-exact" if sha_exact else "perceptual-hash"

    limitations: List[str] = []
    if not _HAS_PIL:
        limitations.append("Pillow not installed; hashes computed from numpy arrays only")
    if query.width < 32 or query.height < 32:
        limitations.append("query asset is very small; perceptual hashes are less reliable")
    if candidate.width < 32 or candidate.height < 32:
        limitations.append("candidate asset is very small; perceptual hashes are less reliable")

    return MatchResult(
        query_source=query.source,
        candidate_source=candidate.source,
        phash_distance=pd,
        dhash_distance=dd,
        ahash_distance=ad,
        sha256_exact=sha_exact,
        confidence_pct=conf,
        matched=matched,
        method=method,
        limitations=limitations,
    )


def match_against_corpus(query: HashResult, corpus: List[HashResult],
                         thresholds: Optional[DetectionThresholds] = None
                         ) -> List[MatchResult]:
    """Match a query hash against every corpus hash, return only matches."""
    out = []
    for c in corpus:
        r = match(query, c, thresholds)
        if r.matched:
            out.append(r)
    out.sort(key=lambda r: r.confidence_pct, reverse=True)
    return out


# ---------------------------------------------------------------------------
# Video keyframe hashing (simple uniform-sampling strategy)
# ---------------------------------------------------------------------------
def hash_video_keyframes(frame_arrays: List["np.ndarray"], source_label: str = "video"
                         ) -> List[HashResult]:
    """Hash a list of keyframes (numpy grayscale arrays) for a video asset.

    The caller is responsible for extracting keyframes; this keeps the
    detector free of a heavy video dependency (ffmpeg/opencv) while still
    supporting frame-level perceptual matching.
    """
    return [hash_array(f, f"{source_label}#frame{i}") for i, f in enumerate(frame_arrays)]


def match_video(query_frames: List[HashResult], candidate_frames: List[HashResult],
                thresholds: Optional[DetectionThresholds] = None) -> float:
    """Return the best per-frame confidence across two keyframe lists."""
    thresholds = thresholds or DetectionThresholds()
    best = 0.0
    for q in query_frames:
        for c in candidate_frames:
            r = match(q, c, thresholds)
            if r.matched and r.confidence_pct > best:
                best = r.confidence_pct
    return best


if __name__ == "__main__":  # pragma: no cover
    import argparse, json
    ap = argparse.ArgumentParser(description="Perceptual-hash infringement detector")
    sub = ap.add_subparsers(dest="cmd", required=True)
    h = sub.add_parser("hash", help="compute hashes for a file")
    h.add_argument("path")
    m = sub.add_parser("match", help="match query file against candidate file")
    m.add_argument("query")
    m.add_argument("candidate")
    a = ap.parse_args()
    if a.cmd == "hash":
        print(json.dumps(hash_file(a.path).to_dict(), indent=2))
    else:
        q = hash_file(a.query); c = hash_file(a.candidate)
        print(json.dumps(match(q, c).to_dict(), indent=2))
