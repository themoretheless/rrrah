# -*- coding: utf-8 -*-
"""knowledge_updater.py - Skill 172: dmca-takedown-assistant

Crawl pipeline: fetches latest academic papers + domain news, scores them,
dedups by SHA-256 of DOI/URL, and appends new entries to
SECOND-KNOWLEDGE-BRAIN.md under section 7 (Knowledge Update Log).

Configuration lives in ``config.dmca_config.KNOWLEDGE_CONFIG`` so the
domain keywords, arxiv categories, and RSS feeds are co-located with the
rest of the skill config.

Dependencies (optional, gracefully degraded if missing):
    pip install requests feedparser python-dateutil

Usage:
    python tools/knowledge_updater.py [--dry-run] [--news-only] [--keywords ...]
"""
from __future__ import annotations

import argparse
import hashlib
import math
import re
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Dict, List, Optional

try:
    import requests
except ImportError:
    requests = None
try:
    import feedparser
except ImportError:
    feedparser = None

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from config.dmca_config import (
    BRAIN_PATH,
    KNOWLEDGE_CONFIG,
)

try:
    from dateutil import parser as dateutil_parser
except ImportError:
    dateutil_parser = None


def fetch_with_retry(url: str, params: Optional[Dict] = None,
                     max_retries: int = 3, base_delay: float = 2.0,
                     timeout: int = 30, user_agent: Optional[str] = None):
    """HTTP GET with exponential backoff. Returns requests.Response or None."""
    if requests is None:
        return None
    headers = {"User-Agent": user_agent or "dmca-takedown-assistant/1.0"}
    for attempt in range(max_retries):
        try:
            if attempt > 0:
                time.sleep(base_delay * (2 ** (attempt - 1)))
            resp = requests.get(url, params=params or {}, timeout=timeout, headers=headers)
            if resp.status_code == 429:
                print("[WARN] 429 on attempt " + str(attempt + 1))
                if attempt < max_retries - 1:
                    continue
                return None
            if resp.status_code >= 500 and attempt < max_retries - 1:
                continue
            resp.raise_for_status()
            return resp
        except Exception as ex:
            print("[WARN] request failed attempt " + str(attempt + 1) + ": " + str(ex))
            if attempt >= max_retries - 1:
                return None
    return None


def compute_hash(identifier: str) -> str:
    return hashlib.sha256(identifier.strip().lower().encode("utf-8")).hexdigest()


def load_existing_hashes(path: Optional[Path] = None) -> set:
    path = path or BRAIN_PATH
    if not path.exists():
        return set()
    hashes = set()
    text = path.read_text(encoding="utf-8")
    # Match DOI/URL lines (table rows and bullet lists) for dedup.
    for m in re.finditer(r"10\.\d{4,9}/[^\s|)]+|https?://\S+", text):
        hashes.add(compute_hash(m.group(0)))
    return hashes


def score_entry(entry: Dict, keywords: List[str], now: datetime) -> float:
    pub = entry.get("published_date")
    recency = 0.0
    if pub is not None:
        try:
            age_days = (now - pub).total_seconds() / 86400.0
            recency = max(0.0, 1.0 - age_days / 730.0)
        except Exception:
            recency = 0.0
    text = ((entry.get("title") or "") + " " + (entry.get("abstract") or "")).lower()
    hits = sum(1 for kw in keywords if kw.lower() in text)
    relevance = min(hits / max(len(keywords), 1), 1.0)
    cit = entry.get("citation_count", 0) or 0
    cit_score = min(math.log1p(cit) / math.log1p(1000), 1.0)
    w = KNOWLEDGE_CONFIG["scoring_weights"]
    return round((recency * w["recency"] + relevance * w["keyword_relevance"]
                  + cit_score * w["citation_count"]) * 10.0, 2)


def _parse_date(s: Optional[str]):
    if not s:
        return None
    if dateutil_parser is not None:
        try:
            return dateutil_parser.parse(s).replace(tzinfo=None)
        except Exception:
            return None
    # minimal ISO fallback
    try:
        return datetime.fromisoformat(s[:19])
    except Exception:
        return None


def fetch_arxiv(keywords: List[str]) -> List[Dict]:
    if requests is None or not KNOWLEDGE_CONFIG["arxiv_categories"]:
        return []
    cats = KNOWLEDGE_CONFIG["arxiv_categories"]
    cat_clause = " OR ".join("cat:" + c for c in cats)
    kw_clause = " OR ".join('"' + k + '"' for k in keywords[:5])
    q = "(" + cat_clause + ") AND (" + kw_clause + ")"
    resp = fetch_with_retry(KNOWLEDGE_CONFIG["arxiv_base"], {
        "search_query": q, "sortBy": "submittedDate", "sortOrder": "descending",
        "max_results": KNOWLEDGE_CONFIG["max_results_per_source"]})
    if resp is None:
        return []
    import xml.etree.ElementTree as ET
    ns = {"atom": "http://www.w3.org/2005/Atom"}
    try:
        root = ET.fromstring(resp.content)
    except Exception:
        return []
    out: List[Dict] = []
    for entry in root.findall("atom:entry", ns):
        t = entry.find("atom:title", ns)
        sm = entry.find("atom:summary", ns)
        i = entry.find("atom:id", ns)
        p = entry.find("atom:published", ns)
        title = (t.text or "").strip().replace("\n", " ") if t is not None else ""
        url = (i.text or "").strip() if i is not None else ""
        if not title or not url:
            continue
        pub = _parse_date(p.text if p is not None else None)
        authors = [a.find("atom:name", ns).text for a in entry.findall("atom:author", ns)
                   if a.find("atom:name", ns) is not None][:3]
        out.append({
            "title": title, "authors": authors,
            "year": pub.year if pub else datetime.now().year,
            "venue": "ArXiv", "doi_or_url": url,
            "abstract": (sm.text or "").strip()[:300] if sm is not None else "",
            "published_date": pub, "citation_count": 0, "source": "arxiv",
        })
    print("[INFO] ArXiv: " + str(len(out)))
    return out


def fetch_semantic_scholar(keywords: List[str]) -> List[Dict]:
    if requests is None:
        return []
    resp = fetch_with_retry(KNOWLEDGE_CONFIG["semantic_scholar_base"], {
        "query": " ".join(keywords[:4]),
        "fields": "title,authors,year,venue,externalIds,abstract,citationCount",
        "limit": KNOWLEDGE_CONFIG["max_results_per_source"]})
    if resp is None:
        return []
    try:
        data = resp.json()
    except Exception:
        return []
    # Semantic Scholar API v1 returns {"data": [...]}; v1 graph returns list.
    papers = data.get("data", data) if isinstance(data, dict) else data
    out: List[Dict] = []
    for p in papers if isinstance(papers, list) else []:
        title = p.get("title", "")
        if not title:
            continue
        year = p.get("year") or datetime.now().year
        ext = p.get("externalIds", {}) or {}
        doi = ext.get("DOI") or ("https://arxiv.org/abs/" + ext["ArXiv"] if ext.get("ArXiv") else "")
        if not doi:
            doi = "https://www.semanticscholar.org/paper/" + str(p.get("paperId", ""))
        out.append({
            "title": title,
            "authors": [a.get("name", "") for a in (p.get("authors") or [])[:3]],
            "year": year, "venue": p.get("venue") or "Unknown",
            "doi_or_url": doi,
            "abstract": (p.get("abstract") or "")[:300],
            "published_date": datetime(year, 1, 1),
            "citation_count": p.get("citationCount", 0) or 0,
            "source": "semantic_scholar",
        })
    print("[INFO] Semantic Scholar: " + str(len(out)))
    return out


def fetch_rss() -> List[Dict]:
    if feedparser is None or not KNOWLEDGE_CONFIG["rss_feeds"]:
        return []
    out: List[Dict] = []
    for url in KNOWLEDGE_CONFIG["rss_feeds"]:
        try:
            feed = feedparser.parse(url)
        except Exception as ex:
            print("[WARN] RSS " + url + " failed: " + str(ex))
            continue
        for item in getattr(feed, "entries", [])[:10]:
            title = item.get("title", "")
            link = item.get("link", "")
            if not title or not link:
                continue
            pp = item.get("published_parsed")
            pub = datetime(*pp[:6]) if pp else datetime.now()
            out.append({
                "title": title, "authors": ["Editorial"], "year": pub.year,
                "venue": "RSS: " + (feed.feed.get("title", "RSS") if hasattr(feed, "feed") else "RSS"),
                "doi_or_url": link,
                "abstract": (item.get("summary", "") or "")[:200],
                "published_date": pub, "citation_count": 0, "source": "rss",
            })
    print("[INFO] RSS: " + str(len(out)))
    return out


def format_entry(entry: Dict, score: float) -> str:
    d = datetime.now().strftime("%Y-%m-%d")
    authors = ", ".join(entry.get("authors", []) or []) or "Unknown"
    return (
        "\n### " + d + " - " + entry.get("title", "Untitled") + "\n"
        "- **Authors:** " + authors + "\n"
        "- **Year:** " + str(entry.get("year", "")) + "\n"
        "- **Venue:** " + str(entry.get("venue", "Unknown")) + "\n"
        "- **DOI/URL:** " + str(entry.get("doi_or_url", "")) + "\n"
        "- **Relevance Score:** " + str(score) + "/10\n"
        "- **Key Finding:** " + (entry.get("abstract", "") or "No abstract available.") + "\n"
    )


def append_to_brain(entries: List[Dict], dry_run: bool = False,
                    brain_path: Optional[Path] = None) -> int:
    brain_path = brain_path or BRAIN_PATH
    if not brain_path.exists():
        print("[ERROR] brain not found: " + str(brain_path))
        return 0
    existing = load_existing_hashes(brain_path)
    now = datetime.now(timezone.utc).replace(tzinfo=None)
    new: List[Dict] = []
    for e in entries:
        doi = e.get("doi_or_url", "")
        if not doi:
            continue
        h = compute_hash(doi)
        if h in existing:
            continue
        existing.add(h)
        new.append(e)
    if not new:
        print("[INFO] no new entries")
        return 0
    for e in new:
        e["_score"] = score_entry(e, KNOWLEDGE_CONFIG["keywords"], now)
    new.sort(key=lambda x: x["_score"], reverse=True)
    new = new[: KNOWLEDGE_CONFIG["max_new_entries_per_run"]]
    text = "".join(format_entry(e, e["_score"]) for e in new)
    if dry_run:
        print("[DRY] would append " + str(len(new)))
        return len(new)
    content = brain_path.read_text(encoding="utf-8")
    if "## 7. Knowledge Update Log" in content:
        content = content.rstrip() + "\n" + text
    else:
        content = content.rstrip() + "\n\n## 7. Knowledge Update Log\n" + text
    brain_path.write_text(content, encoding="utf-8")
    print("[INFO] appended " + str(len(new)))
    return len(new)


def main() -> int:
    ap = argparse.ArgumentParser(description="DMCA knowledge-base crawl pipeline")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--news-only", action="store_true")
    ap.add_argument("--keywords", nargs="+", default=KNOWLEDGE_CONFIG["keywords"])
    a = ap.parse_args()
    print("[START] " + datetime.now().isoformat() + " dry=" + str(a.dry_run)
          + " news=" + str(a.news_only))
    entries: List[Dict] = []
    if not a.news_only:
        entries += fetch_arxiv(a.keywords)
        time.sleep(1)
        entries += fetch_semantic_scholar(a.keywords)
        time.sleep(1)
    entries += fetch_rss()
    print("[INFO] candidates: " + str(len(entries)))
    n = append_to_brain(entries, a.dry_run)
    print("[DONE] appended " + str(n))
    return 0


if __name__ == "__main__":
    sys.exit(main())
