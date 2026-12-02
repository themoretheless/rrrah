# -*- coding: utf-8 -*-
"""Central configuration for the dmca-takedown-assistant skill.

All jurisdiction templates, designated-agent registry, detection thresholds,
and default schedules live here so the rest of the codebase stays declarative.
Importing this module must never perform network access or filesystem writes.
"""
from __future__ import annotations

import os
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Tuple

ROOT = Path(__file__).resolve().parent.parent
SKILLS = ROOT / "skills"
TOOLS = ROOT / "tools"
CONFIG = ROOT / "config"
EVIDENCE_STORE = ROOT / "evidence_store"
LOG_DIR = ROOT / "logs"
BRAIN_PATH = ROOT / "SECOND-KNOWLEDGE-BRAIN.md"

VERSION = "2.0.0"
SKILL_NAME = "dmca-takedown-assistant"


# ---------------------------------------------------------------------------
# Verdict categories (single-select, declared by sub-advisor)
# ---------------------------------------------------------------------------
VERDICTS: Tuple[str, ...] = (
    "Takedown Ready",
    "Partial (some jurisdictions)",
    "Insufficient Evidence",
    "Inconclusive",
)


# ---------------------------------------------------------------------------
# Evidence hierarchy tiers (used by quality gate U3)
# ---------------------------------------------------------------------------
TIERS: Dict[str, int] = {
    "Tier 1": 1,  # systematic review / meta-analysis / official standard
    "Tier 2": 2,  # peer-reviewed paper / RCT
    "Tier 3": 3,  # industry report / professional guideline
    "Tier 4": 4,  # news / blog / vendor
}


# ---------------------------------------------------------------------------
# Jurisdiction catalogue. Each entry maps a jurisdiction key to the legal
# regime that governs the notice-and-takedown process for that territory.
# ---------------------------------------------------------------------------
JURISDICTIONS: Dict[str, Dict[str, str]] = {
    "US": {
        "regime": "DMCA 17 USC 512",
        "agent_registry": "https://www.copyright.gov/dmca-directory/",
        "counter_notice_window_days": "10-14",
        "putback_after_days": "14",
        "language": "en",
    },
    "EU": {
        "regime": "DSM Directive (EU) 2019/790 Art. 17 + E-Commerce Directive 2000/31/EC",
        "agent_registry": "https://digital-strategy.ec.europa.eu/en/policies/copyright",
        "counter_notice_window_days": "10-14",
        "putback_after_days": "10",
        "language": "en",
    },
    "UK": {
        "regime": "Copyright, Designs and Patents Act 1988 s.97A + Online Safety Act 2023",
        "agent_registry": "https://www.gov.uk/government/organisations/intellectual-property-office",
        "counter_notice_window_days": "10-14",
        "putback_after_days": "10",
        "language": "en",
    },
    "DE": {
        "regime": "Urheberrechtsgesetz (UrhG) + DSM-Umsetzungsgesetz (Art. 17)",
        "agent_registry": "https://www.dpma.de/english/",
        "counter_notice_window_days": "10",
        "putback_after_days": "10",
        "language": "de",
    },
    "FR": {
        "regime": "Code de la propriete intellectuelle + Directive DSM",
        "agent_registry": "https://www.inpi.fr/",
        "counter_notice_window_days": "10",
        "putback_after_days": "10",
        "language": "fr",
    },
    "JP": {
        "regime": "Copyright Act (Act No. 48 of 1970) + Provider Liability Limitation Act",
        "agent_registry": "https://www.cric.or.jp/english/",
        "counter_notice_window_days": "7-14",
        "putback_after_days": "14",
        "language": "ja",
    },
    "VN": {
        "regime": "Civil Code 2015 + Law on Intellectual Property (2005, amended 2022) + Decree 17/2023/ND-CP",
        "agent_registry": "https://www.noip.gov.vn/",
        "counter_notice_window_days": "15",
        "putback_after_days": "15",
        "language": "vi",
    },
    "BR": {
        "regime": "Lei de Direitos Autorais (Lei 9.610/1998) + Marco Civil da Internet (Lei 12.965/2014)",
        "agent_registry": "http://www.planalto.gov.br/",
        "counter_notice_window_days": "10",
        "putback_after_days": "10",
        "language": "pt-BR",
    },
    "CA": {
        "regime": "Copyright Act (R.S.C. 1985, c. C-42) Notice-and-Notice regime s.41.25",
        "agent_registry": "https://www.ic.gc.ca/",
        "counter_notice_window_days": "n/a (notice-and-notice)",
        "putback_after_days": "n/a",
        "language": "en",
    },
    "AU": {
        "regime": "Copyright Act 1968 + Online Copyright Infringement Scheme",
        "agent_registry": "https://www.copyright.gov.au/",
        "counter_notice_window_days": "10",
        "putback_after_days": "10",
        "language": "en",
    },
    "OTHER": {
        "regime": "Berne Convention + national copyright law (procedure unknown)",
        "agent_registry": "WIPO https://www.wipo.int/directory/en/",
        "counter_notice_window_days": "unknown",
        "putback_after_days": "unknown",
        "language": "en",
    },
}


# ---------------------------------------------------------------------------
# Country-code -> jurisdiction map. Country codes resolve via ccTLD,
# WHOIS/registry country, or explicit user statement.
# ---------------------------------------------------------------------------
COUNTRY_TO_JURISDICTION: Dict[str, str] = {
    "US": "US",
    "EU": "EU",
    "GB": "UK", "UK": "UK",
    "DE": "DE",
    "FR": "FR",
    "JP": "JP",
    "VN": "VN",
    "BR": "BR",
    "CA": "CA",
    "AU": "AU",
}


# ---------------------------------------------------------------------------
# ccTLD -> jurisdiction map (used by jurisdiction_classifier when WHOIS
# data is unavailable).
# ---------------------------------------------------------------------------
CCTLD_TO_JURISDICTION: Dict[str, str] = {
    "us": "US",
    "com": "US",  # default for generic TLDs
    "net": "US",
    "org": "US",
    "io": "US",  # default
    "eu": "EU",
    "uk": "UK", "co.uk": "UK",
    "de": "DE",
    "fr": "FR",
    "jp": "JP",
    "vn": "VN", "com.vn": "VN",
    "br": "BR", "com.br": "BR",
    "ca": "CA",
    "au": "AU", "com.au": "AU",
}


# ---------------------------------------------------------------------------
# Designated-agent registry for major platforms (publicly documented).
# Extended at runtime by evidence_collector. Keeping a static fallback lets
# notice generation proceed when live lookup fails (degradation Level 2).
# ---------------------------------------------------------------------------
PLATFORM_AGENTS: Dict[str, Dict[str, str]] = {
    "youtube.com": {
        "agent": "Google LLC, YouTube Copyright",
        "email": "copyright@youtube.com",
        "url": "https://support.google.com/youtube/answer/2807622",
        "form": "https://support.google.com/legal/troubleshooter/1114105",
    },
    "google.com": {
        "agent": "Google LLC",
        "email": "LTS-Copyright@google.com",
        "url": "https://support.google.com/legal/troubleshooter/1114105",
        "form": "https://www.google.com/support/legal/troubleshooter/1114105",
    },
    "facebook.com": {
        "agent": "Meta Platforms, Inc.",
        "email": "ip@fb.com",
        "url": "https://www.facebook.com/help/ip",
        "form": "https://www.facebook.com/help/contact/208325323120823",
    },
    "instagram.com": {
        "agent": "Meta Platforms, Inc.",
        "email": "ip@instagram.com",
        "url": "https://help.instagram.com/452253911811458",
        "form": "https://help.instagram.com/contact/208362569524977",
    },
    "twitter.com": {
        "agent": "X Corp.",
        "email": "copyright@x.com",
        "url": "https://help.twitter.com/forms/dmca",
        "form": "https://help.twitter.com/forms/dmca",
    },
    "x.com": {
        "agent": "X Corp.",
        "email": "copyright@x.com",
        "url": "https://help.x.com/forms/dmca",
        "form": "https://help.x.com/forms/dmca",
    },
    "tiktok.com": {
        "agent": "TikTok Inc.",
        "email": "copyright@tiktok.com",
        "url": "https://www.tiktok.com/legal/copyright-policy",
        "form": "https://www.tiktok.com/legal/report/feedback",
    },
    "reddit.com": {
        "agent": "Reddit, Inc.",
        "email": "copyright@reddit.com",
        "url": "https://www.redditinc.com/policies/copyright-policy",
        "form": "https://www.reddit.com/report",
    },
    "twitch.tv": {
        "agent": "Twitch Interactive, Inc.",
        "email": "dmca@twitch.tv",
        "url": "https://help.twitch.tv/s/article/dmca-guidelines",
        "form": "https://www.twitch.tv/p/legal/dmca/",
    },
    "github.com": {
        "agent": "GitHub, Inc.",
        "email": "copyright@github.com",
        "url": "https://docs.github.com/articles/guide-to-submitting-a-dmca-takedown-notice",
        "form": "https://github.com/contact/dmca",
    },
    "pinterest.com": {
        "agent": "Pinterest, Inc.",
        "email": "copyright@pinterest.com",
        "url": "https://policy.pinterest.com/copyright",
        "form": "https://policy.pinterest.com/copyright",
    },
}


# ---------------------------------------------------------------------------
# Perceptual-hash detection thresholds (Hamming distance, 64-bit hashes).
# Tuned to balance false positives vs false negatives for typical asset use.
# ---------------------------------------------------------------------------
@dataclass
class DetectionThresholds:
    phash_match_distance: int = 8          # pHash: <=8 bits differ out of 64
    dhash_match_distance: int = 10
    ahash_match_distance: int = 12
    exact_sha256_match: bool = True        # any SHA256 equality = exact copy
    video_phash_match_distance: int = 12   # per-frame pHash for video keyframes
    min_confidence_pct: float = 85.0       # below this => Insufficient Evidence


# ---------------------------------------------------------------------------
# Takedown notice element checklist (DMCA 17 USC 512(c)(3)(A)(i-vi)).
# G1 enforces every element below is present before the notice is delivered.
# ---------------------------------------------------------------------------
NOTICE_ELEMENTS: List[str] = [
    "complainant_signature",        # physical or electronic signature
    "owner_identification",         # identification of copyrighted work
    "infringing_material_location", # URL / identification of infringing material
    "contact_info",                 # address / phone / email of complainant
    "good_faith_statement",         # good-faith belief of unauthorized use
    "accuracy_perjury_statement",   # accuracy + authority under penalty of perjury
]


# ---------------------------------------------------------------------------
# Knowledge-crawl configuration for tools/knowledge_updater.py.
# Categories and RSS feeds are real targets relevant to copyright enforcement.
# ---------------------------------------------------------------------------
KNOWLEDGE_CONFIG: Dict[str, object] = {
    "domain": "Digital Copyright Enforcement & DMCA Takedown Automation",
    "keywords": [
        "DMCA takedown notice",
        "copyright infringement detection",
        "perceptual hash content fingerprint",
        "EU DSM Article 17",
        "Berne Convention copyright",
        "safe harbor notice takedown",
        "online copyright enforcement",
        "content copy detection video",
    ],
    "arxiv_categories": ["cs.CR", "cs.CY", "cs.MM", "cs.IR"],
    "arxiv_base": "https://export.arxiv.org/api/query",
    "semantic_scholar_base": "https://api.semanticscholar.org/graph/v1/paper/search",
    "rss_feeds": [
        "https://www.wipo.int/news/en/rss.xml",
        "https://www.copyright.gov/rss.xml",
        "https://www.eff.org/rss/updates.xml",
        "https://lumendatabase.org/rss/notices",
        "https://www.aip.org/news.rss",
    ],
    "scoring_weights": {
        "recency": 0.4,
        "keyword_relevance": 0.4,
        "citation_count": 0.2,
    },
    "max_results_per_source": 10,
    "max_new_entries_per_run": 20,
}


@dataclass
class AppConfig:
    skill_name: str = SKILL_NAME
    version: str = VERSION
    evidence_store: Path = EVIDENCE_STORE
    log_dir: Path = LOG_DIR
    brain_path: Path = BRAIN_PATH
    thresholds: DetectionThresholds = field(default_factory=DetectionThresholds)
    request_timeout_s: int = 30
    max_retries: int = 3
    base_retry_delay: float = 2.0
    user_agent: str = (
        f"{SKILL_NAME}/{VERSION} (DMCA takedown assistant; +https://github.com/)"
    )


def ensure_dirs() -> None:
    """Idempotently create runtime directories used by the tools."""
    for d in (EVIDENCE_STORE, LOG_DIR):
        d.mkdir(parents=True, exist_ok=True)


def env_bool(name: str, default: bool = False) -> bool:
    val = os.environ.get(name)
    if val is None:
        return default
    return val.strip().lower() in {"1", "true", "yes", "on"}


DEFAULT_CONFIG = AppConfig()
