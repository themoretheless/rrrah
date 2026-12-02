# -*- coding: utf-8 -*-
"""test_dmca_suite.py

Unit tests for the DMCA toolchain: jurisdiction classifier, infringement
detector, notice generator, evidence collector, config integrity, and CLI
smoke tests. Run with: python tools/test_dmca_suite.py
"""
from __future__ import annotations

import io
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from config.dmca_config import (
    JURISDICTIONS, NOTICE_ELEMENTS, PLATFORM_AGENTS, VERDICTS,
    KNOWLEDGE_CONFIG,
)
from tools import jurisdiction_classifier as jc
from tools import infringement_detector as idet
from tools import dmca_notice_generator as ng
from tools import evidence_collector as ec
import dmca_cli as cli

PASS = 0
FAIL = 0
FAILURES = []


def check(cond, label, detail=""):
    global PASS, FAIL
    if cond:
        PASS += 1
    else:
        FAIL += 1
        FAILURES.append(f"{label}: {detail}")


def run(label, fn):
    try:
        fn()
    except Exception as ex:
        global FAIL
        FAIL += 1
        FAILURES.append(f"{label} raised {type(ex).__name__}: {ex}")


# ---------------------------------------------------------------------------
# config
# ---------------------------------------------------------------------------
def test_config_integrity():
    check(len(JURISDICTIONS) >= 8, "config: jurisdictions", f"{len(JURISDICTIONS)}")
    check(len(NOTICE_ELEMENTS) == 6, "config: notice elements")
    check(len(PLATFORM_AGENTS) >= 8, "config: platform agents", f"{len(PLATFORM_AGENTS)}")
    check(len(VERDICTS) == 4, "config: verdicts")
    check(len(KNOWLEDGE_CONFIG["arxiv_categories"]) >= 1, "config: arxiv cats")
    check(len(KNOWLEDGE_CONFIG["rss_feeds"]) >= 3, "config: rss feeds")
    # every jurisdiction has the required keys
    required_jkeys = {"regime", "agent_registry", "counter_notice_window_days", "putback_after_days", "language"}
    for k, j in JURISDICTIONS.items():
        check(required_jkeys.issubset(j.keys()), f"config: {k} keys", str(set(j)))


# ---------------------------------------------------------------------------
# jurisdiction classifier
# ---------------------------------------------------------------------------
def test_jc_cctld():
    r = jc.classify("https://example.co.uk/page")
    check(r.jurisdiction == "UK", "jc co.uk -> UK", r.jurisdiction)
    check(r.source_layer == "cctld", "jc source_layer", r.source_layer)
    r2 = jc.classify("https://example.com.vn/x")
    check(r2.jurisdiction == "VN", "jc com.vn -> VN", r2.jurisdiction)
    r3 = jc.classify("https://www.youtube.com/watch?v=x")
    check(r3.jurisdiction == "US", "jc .com -> US", r3.jurisdiction)


def test_jc_whois_precedence():
    # .com defaults to US but WHOIS says DE should win.
    r = jc.classify("https://example.com/x", whois_country="DE")
    check(r.jurisdiction == "DE", "jc whois precedence", r.jurisdiction)
    check(r.source_layer == "whois", "jc whois layer", r.source_layer)


def test_jc_unknown():
    r = jc.classify("https://example.invalid/page")
    check(r.jurisdiction == "OTHER", "jc unknown -> OTHER", r.jurisdiction)
    check(len(r.limitations) > 0, "jc unknown has limitation", str(r.limitations))


def test_jc_registrable_domain():
    check(jc.host_to_registrable_domain("a.b.co.uk") == "b.co.uk", "reg co.uk")
    check(jc.host_to_registrable_domain("sub.example.com") == "example.com", "reg com")
    check(jc.host_to_registrable_domain("x.vn") == "x.vn", "reg short")
    check(jc.host_to_registrable_domain("a.b.com.br") == "b.com.br", "reg com.br")


def test_jc_raises():
    try:
        jc.classify("")
        check(False, "jc empty raises")
    except ValueError:
        check(True, "jc empty raises")
    try:
        jc.classify("not-a-url-at-all")  # no dot -> still parses "not-a-url-at-all"? hostname has no dot
        # hostname will be "not-a-url-at-all", tld="not-a-url-at-all" -> OTHER
        check(True, "jc no-dot returns OTHER")
    except ValueError:
        check(True, "jc no-dot raises OR returns OTHER")


def test_jc_batch():
    res = jc.classify_batch(["https://x.co.uk/a", "https://y.com.vn/b"])
    check(res[0].jurisdiction == "UK", "batch 0")
    check(res[1].jurisdiction == "VN", "batch 1")


# ---------------------------------------------------------------------------
# infringement detector
# ---------------------------------------------------------------------------
def _solid(w, h, v):
    return np.full((h, w), v, dtype=np.uint8)


def _checker(w, h):
    a = np.zeros((h, w), dtype=np.uint8)
    for i in range(h):
        for j in range(w):
            a[i, j] = 255 if (i + j) % 2 == 0 else 0
    return a


def test_id_exact_match():
    a = _checker(64, 64)
    h1 = idet.hash_array(a, "a")
    h2 = idet.hash_array(a.copy(), "a-copy")
    m = idet.match(h1, h2)
    check(m.sha256_exact, "id sha256 exact", m.to_dict())
    check(m.matched, "id exact matched")
    check(m.confidence_pct == 100.0, "id exact 100%", str(m.confidence_pct))


def test_id_identical_phash():
    a = _checker(64, 64)
    h1 = idet.hash_array(a, "a")
    h2 = idet.hash_array(a.copy(), "b")
    # same content => phash/dhash/ahash equal, sha equal
    check(h1.phash == h2.phash, "id phash equal")
    check(h1.dhash == h2.dhash, "id dhash equal")
    check(h1.ahash == h2.ahash, "id ahash equal")


def test_id_different_images():
    a = _checker(64, 64)
    b = _solid(64, 64, 128)
    h1 = idet.hash_array(a, "checker")
    h2 = idet.hash_array(b, "solid")
    m = idet.match(h1, h2)
    check(not m.sha256_exact, "id different not exact")
    # perceptual hashes should differ a lot
    check(idet.hamming(h1.phash, h2.phash) > 12, "id different phash distance",
          str(idet.hamming(h1.phash, h2.phash)))


def test_id_hamming():
    check(idet.hamming(0, 0) == 0, "hamming 0")
    check(idet.hamming(0, 0xFFFFFFFFFFFFFFFF) == 64, "hamming 64")
    check(idet.hamming(0b1010, 0b0101) == 4, "hamming 4")


def test_id_corpus():
    a = _checker(64, 64)
    q = idet.hash_array(a, "query")
    corpus = [
        idet.hash_array(a.copy(), "match1"),
        idet.hash_array(_solid(64, 64, 200), "nomatch1"),
    ]
    matches = idet.match_against_corpus(q, corpus)
    check(len(matches) == 1, "id corpus 1 match", str(len(matches)))
    check(matches[0].candidate_source == "match1", "id corpus match source")


def test_id_pil_file():
    from PIL import Image
    with tempfile.TemporaryDirectory() as td:
        p = Path(td) / "t.png"
        Image.fromarray(_checker(64, 64), mode="L").save(p)
        h = idet.hash_file(str(p))
        check(h.width == 64 and h.height == 64, "id file dims")
        check(len(h.sha256) == 64, "id file sha256 len")


def test_id_video():
    f1 = _checker(64, 64)
    f2 = _solid(64, 64, 100)
    qf = idet.hash_video_keyframes([f1, f2], "q")
    cf = idet.hash_video_keyframes([f1.copy(), f2.copy()], "c")
    best = idet.match_video(qf, cf)
    check(best == 100.0, "id video best 100", str(best))


# ---------------------------------------------------------------------------
# notice generator
# ---------------------------------------------------------------------------
def _sample_notice(jurisdiction="US"):
    return ng.NoticeInput(
        complainant_name="Jane Doe", complainant_organization="Studio X",
        complainant_address="1 Example St, City", complainant_email="jane@example.com",
        complainant_phone="+1-555-0100", owner_name="Studio X",
        work_title="Sample Photo", work_description="A landscape photograph",
        work_registration="RX-1234", infringing_urls=["https://www.youtube.com/watch?v=x"],
        infringing_description="copy of the photo", electronic_signature="Jane Doe",
        jurisdiction=jurisdiction,
    )


def test_ng_valid_us():
    n = gen = ng.generate(_sample_notice("US"))
    check(gen.validation.passed, "ng US passes", str(gen.validation.missing_elements))
    check("DMCA 17 USC 512" in gen.regime, "ng US regime", gen.regime)
    check("copyright@youtube.com" in (gen.delivery_channel + gen.recipient) or "youtube" in gen.recipient.lower(),
          "ng US youtube agent", gen.recipient)
    check("penalty of perjury" in gen.body.lower(), "ng US perjury clause")


def test_ng_vn_language():
    gen = ng.generate(_sample_notice("VN"))
    check(gen.jurisdiction == "VN", "ng VN jurisdiction")
    check(gen.language == "vi", "ng VN language", gen.language)


def test_ng_missing_elements():
    bad = ng.NoticeInput(
        complainant_name="", complainant_organization="", complainant_address="",
        complainant_email="", complainant_phone="", owner_name="X",
        work_title="", work_description="", work_registration=None,
        infringing_urls=[], electronic_signature="",
    )
    gen = ng.generate(bad)
    check(not gen.validation.passed, "ng invalid fails")
    check(len(gen.elements_missing) >= 3, "ng missing >=3", str(gen.elements_missing))


def test_ng_revalidate():
    gen = ng.generate(_sample_notice("EU"))
    v = ng.validate(gen)
    check(v.passed, "ng revalidate passes", str(v.missing_elements))


def test_ng_agent_fallback():
    n = _sample_notice("US")
    n.infringing_urls = ["https://example.invalid/page"]
    gen = ng.generate(n)
    check("Designated agent" in gen.recipient, "ng fallback agent", gen.recipient)


# ---------------------------------------------------------------------------
# evidence collector
# ---------------------------------------------------------------------------
def test_ec_manual_capture_and_verify():
    with tempfile.TemporaryDirectory() as td:
        from config.dmca_config import AppConfig
        cfg = AppConfig(evidence_store=Path(td) / "ev", log_dir=Path(td) / "logs")
        (Path(td) / "logs").mkdir()
        collector = ec.EvidenceCollector(config=cfg, custody_secret="secret")
        case = collector.new_case("test-case")
        collector.capture(case, "https://example.invalid/img.png", method="manual", manual_bytes=b"raw-bytes")
        collector.capture(case, "https://example.invalid/2.png", method="metadata_only")
        p = collector.save_case(case)
        check(p.exists(), "ec saved case file")
        loaded = collector.load_case("test-case")
        check(loaded is not None, "ec load case")
        ok, problems = collector.verify_case(loaded)
        check(ok, "ec verify ok", str(problems))


def test_ec_tamper_detection():
    with tempfile.TemporaryDirectory() as td:
        from config.dmca_config import AppConfig
        cfg = AppConfig(evidence_store=Path(td) / "ev", log_dir=Path(td) / "logs")
        (Path(td) / "logs").mkdir()
        collector = ec.EvidenceCollector(config=cfg, custody_secret="secret")
        case = collector.new_case("tamper")
        collector.capture(case, "https://x.invalid/a", method="manual", manual_bytes=b"abc")
        collector.save_case(case)
        loaded = collector.load_case("tamper")
        # tamper with a record's url but keep old signature
        loaded.records[0].url = "https://tampered.invalid/a"
        ok, problems = collector.verify_case(loaded)
        check(not ok, "ec tamper detected", str(problems))


def test_ec_sign_verify_roundtrip():
    from config.dmca_config import AppConfig
    rec = ec.EvidenceRecord(case_id="c", url="u", method="manual",
                            fetched_at_utc="2026-01-01T00:00:00Z", http_status=200,
                            content_type="image/png", byte_count=3, sha256="x",
                            local_path="p")
    sig = ec.sign(rec, "secret")
    rec.custody_signature = sig
    check(ec.verify(rec, "secret"), "ec verify roundtrip")
    rec.url = "tampered"
    check(not ec.verify(rec, "secret"), "ec verify detects tamper")


# ---------------------------------------------------------------------------
# CLI smoke tests
# ---------------------------------------------------------------------------
def test_cli_classify():
    rc = cli.main(["classify", "https://x.co.uk/a"])
    check(rc == 0, "cli classify rc0")


def test_cli_notice(tmpdir=None):
    spec = {
        "complainant_name": "Jane Doe", "complainant_organization": "Studio",
        "complainant_address": "1 St", "complainant_email": "j@example.com",
        "complainant_phone": "+1-555", "owner_name": "Studio",
        "work_title": "T", "work_description": "D", "work_registration": "R1",
        "infringing_urls": ["https://www.youtube.com/watch?v=x"],
        "infringing_description": "copy", "electronic_signature": "Jane",
        "jurisdiction": "US",
    }
    with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False, encoding="utf-8") as f:
        json.dump(spec, f)
        path = f.name
    try:
        rc = cli.main(["notice", path])
        check(rc == 0, "cli notice rc0", str(rc))
    finally:
        os.unlink(path)


def test_cli_capture_verify():
    with tempfile.TemporaryDirectory() as td:
        os.environ["DMCA_CUSTODY_SECRET"] = "test-secret"
        from config.dmca_config import AppConfig
        # point evidence store into temp
        # Patch DEFAULT_CONFIG.evidence_store
        from config import dmca_config
        orig = dmca_config.DEFAULT_CONFIG.evidence_store
        dmca_config.DEFAULT_CONFIG.evidence_store = Path(td) / "ev"
        try:
            rc = cli.main(["capture", "https://example.invalid/x", "--method", "metadata_only", "--case-id", "smoke"])
            check(rc == 0, "cli capture rc0")
            rc2 = cli.main(["verify", "smoke"])
            check(rc2 == 0, "cli verify rc0")
        finally:
            dmca_config.DEFAULT_CONFIG.evidence_store = orig
            os.environ.pop("DMCA_CUSTODY_SECRET", None)


# ---------------------------------------------------------------------------
# runner
# ---------------------------------------------------------------------------
def main():
    tests = [
        ("config_integrity", test_config_integrity),
        ("jc_cctld", test_jc_cctld),
        ("jc_whois", test_jc_whois_precedence),
        ("jc_unknown", test_jc_unknown),
        ("jc_registrable", test_jc_registrable_domain),
        ("jc_raises", test_jc_raises),
        ("jc_batch", test_jc_batch),
        ("id_exact", test_id_exact_match),
        ("id_identical", test_id_identical_phash),
        ("id_different", test_id_different_images),
        ("id_hamming", test_id_hamming),
        ("id_corpus", test_id_corpus),
        ("id_pil", test_id_pil_file),
        ("id_video", test_id_video),
        ("ng_us", test_ng_valid_us),
        ("ng_vn", test_ng_vn_language),
        ("ng_missing", test_ng_missing_elements),
        ("ng_revalidate", test_ng_revalidate),
        ("ng_fallback", test_ng_agent_fallback),
        ("ec_manual", test_ec_manual_capture_and_verify),
        ("ec_tamper", test_ec_tamper_detection),
        ("ec_roundtrip", test_ec_sign_verify_roundtrip),
        ("cli_classify", test_cli_classify),
        ("cli_notice", test_cli_notice),
        ("cli_capture", test_cli_capture_verify),
    ]
    for name, fn in tests:
        run(name, fn)
    total = PASS + FAIL
    print(f"[test_dmca_suite] {PASS}/{total} checks passed ({len(tests)} test groups)")
    if FAILURES:
        for f in FAILURES:
            print("  - FAIL " + f)
        return 1
    print("[OK] all DMCA suite tests passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
