# -*- coding: utf-8 -*-
"""test_knowledge_updater.py - Skill 172: dmca-takedown-assistant

Validation: hash dedup, scoring, entry formatting, dedup-on-append, config
integrity. No network access; all tests run offline.
"""
from __future__ import annotations

import datetime
import os
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT.parent))

import knowledge_updater as ku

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


def test_hash():
    a = ku.compute_hash("https://x.com/1")
    b = ku.compute_hash("https://x.com/1")
    check(a == b, "dedup hash stable")
    check(ku.compute_hash("https://x.com/2") != a, "dedup hash distinct")
    check(ku.compute_hash("  HTTPS://X.COM/1  ") == a, "dedup hash normalizes")


def test_score_range():
    e = {"title": ku.KNOWLEDGE_CONFIG["domain"],
         "abstract": ku.KNOWLEDGE_CONFIG["domain"],
         "published_date": datetime.datetime.now(),
         "citation_count": 10}
    s = ku.score_entry(e, ku.KNOWLEDGE_CONFIG["keywords"], datetime.datetime.now())
    check(0 <= s <= 10, "score in [0,10]", str(s))
    # an old entry with no keyword hits should score lower than a fresh matching one.
    old = {"title": "unrelated topic", "abstract": "",
           "published_date": datetime.datetime(2000, 1, 1), "citation_count": 0}
    s_old = ku.score_entry(old, ku.KNOWLEDGE_CONFIG["keywords"], datetime.datetime.now())
    check(s > s_old, "score ordering", f"{s} vs {s_old}")


def test_format():
    txt = ku.format_entry({"title": "T", "authors": ["A"], "year": 2026, "venue": "V",
                          "doi_or_url": "https://x", "abstract": "ab"}, 5.0)
    check("DOI/URL:" in txt, "format has DOI/URL")
    check("Relevance Score:" in txt, "format has score")
    check("Authors:" in txt, "format has authors")


def test_dedup_append():
    with tempfile.TemporaryDirectory() as td:
        brain = Path(td) / "brain.md"
        brain.write_text("## 7. Knowledge Update Log\n", encoding="utf-8")
        entries = [{"title": "A", "authors": ["X"], "year": 2026, "venue": "V",
                    "doi_or_url": "https://doi.org/10.1000/abc", "abstract": "ab"}]
        n1 = ku.append_to_brain(entries, dry_run=False, brain_path=brain)
        check(n1 == 1, "append first", str(n1))
        # same entry again -> dedup
        n2 = ku.append_to_brain(entries, dry_run=False, brain_path=brain)
        check(n2 == 0, "dedup second", str(n2))
        content = brain.read_text(encoding="utf-8")
        check(content.count("10.1000/abc") == 1, "single append in brain")


def test_config_real_targets():
    cfg = ku.KNOWLEDGE_CONFIG
    check(len(cfg["arxiv_categories"]) >= 1, "config has arxiv cats", str(cfg["arxiv_categories"]))
    check(len(cfg["rss_feeds"]) >= 3, "config has rss feeds", str(len(cfg["rss_feeds"])))


def main():
    test_hash()
    test_score_range()
    test_format()
    test_dedup_append()
    test_config_real_targets()
    total = PASS + FAIL
    print(f"[test_knowledge_updater] {PASS}/{total} checks passed")
    if FAILURES:
        for f in FAILURES:
            print("  - FAIL " + f)
        return 1
    print("[OK] all knowledge_updater tests passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
