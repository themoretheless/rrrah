# -*- coding: utf-8 -*-
"""jurisdiction_classifier.py

Resolve the legal jurisdiction for a suspected infringing URL.

The classifier operates in three layers, matching graceful-degradation levels:

    Layer 1 (offline, deterministic): parse the hostname and ccTLD.
    Layer 2 (offline, deterministic): consult a WHOIS country if supplied.
    Layer 3 (degraded, flagged): return Berne / "OTHER" with a limitation flag.

Live WHOIS/geo lookups are intentionally NOT performed inside this module so
that the classifier is fully deterministic, side-effect free, and unit
testable offline. The evidence_collector.py module performs live enrichment
and feeds results back in through classify().
"""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Dict, List, Optional, Tuple
from urllib.parse import urlsplit

try:
    from config.dmca_config import (
        CCTLD_TO_JURISDICTION,
        COUNTRY_TO_JURISDICTION,
        JURISDICTIONS,
    )
except ImportError:  # pragma: no cover - allow direct invocation from tools/
    import sys
    from pathlib import Path
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    from config.dmca_config import (
        CCTLD_TO_JURISDICTION,
        COUNTRY_TO_JURISDICTION,
        JURISDICTIONS,
    )


@dataclass
class JurisdictionResult:
    jurisdiction: str
    regime: str
    agent_registry: str
    counter_notice_window_days: str
    putback_after_days: str
    language: str
    source_layer: str            # "cctld" | "whois" | "berne_default"
    limitations: List[str] = field(default_factory=list)

    def to_dict(self) -> Dict[str, object]:
        return {
            "jurisdiction": self.jurisdiction,
            "regime": self.regime,
            "agent_registry": self.agent_registry,
            "counter_notice_window_days": self.counter_notice_window_days,
            "putback_after_days": self.putback_after_days,
            "language": self.language,
            "source_layer": self.source_layer,
            "limitations": list(self.limitations),
        }


def _normalize_host(url: str) -> str:
    if "://" not in url:
        url = "https://" + url
    host = urlsplit(url).hostname or ""
    return host.lower().strip()


def host_to_registrable_domain(host: str) -> str:
    """Return the registrable domain (effective TLD + 1 label).

    Implementation handles the most common multi-part ccTLDs (co.uk, com.vn,
    com.br, com.au) without pulling in a PSL dependency; falls back to the
    last two labels otherwise. This keeps the module dependency-free and
    deterministic.
    """
    if not host:
        return ""
    parts = host.split(".")
    if len(parts) <= 2:
        return host
    last_two = ".".join(parts[-2:])
    last_three = ".".join(parts[-3:])
    multi_part_tlds = {"co.uk", "com.vn", "com.br", "com.au", "co.jp", "co.kr",
                       "com.cn", "com.tw", "co.in", "com.mx"}
    if last_two in multi_part_tlds and len(parts) >= 3:
        return last_three
    return last_two


def classify(url: str, whois_country: Optional[str] = None) -> JurisdictionResult:
    """Classify a single URL into a jurisdiction.

    Args:
        url: suspected infringing URL.
        whois_country: optional ISO-3166 alpha-2 country code (e.g. "US"),
            typically supplied by evidence_collector.py after a live lookup.
            When supplied it takes precedence over the ccTLD guess.

    Returns:
        JurisdictionResult with the resolved legal regime and any limitations.
    """
    if not url or not isinstance(url, str):
        raise ValueError("url must be a non-empty string")

    host = _normalize_host(url)
    if not host:
        raise ValueError("could not parse a hostname from url: %r" % (url,))

    reg_domain = host_to_registrable_domain(host)
    tld = reg_domain.split(".")[-1] if reg_domain else ""

    # Layer 2: WHOIS country wins if provided and known.
    if whois_country:
        cc = whois_country.upper().strip()
        jkey = COUNTRY_TO_JURISDICTION.get(cc)
        if jkey:
            return _result(jkey, "whois")

    # Layer 1: ccTLD / generic-TLD lookup.
    jkey = _lookup_by_tld(reg_domain, tld)
    if jkey:
        return _result(jkey, "cctld")

    # Layer 3: degraded default.
    res = _result("OTHER", "berne_default")
    res.limitations.append(
        "Host TLD and WHOIS country did not resolve to a known jurisdiction; "
        "defaulting to Berne Convention + national law. Verify jurisdiction "
        "before sending a notice."
    )
    return res


def _lookup_by_tld(reg_domain: str, tld: str) -> Optional[str]:
    # Try the full registrable domain (covers co.uk etc.) first.
    if reg_domain in CCTLD_TO_JURISDICTION:
        return CCTLD_TO_JURISDICTION[reg_domain]
    if tld in CCTLD_TO_JURISDICTION:
        return CCTLD_TO_JURISDICTION[tld]
    return None


def _result(jkey: str, layer: str) -> JurisdictionResult:
    j = JURISDICTIONS[jkey]
    return JurisdictionResult(
        jurisdiction=jkey,
        regime=j["regime"],
        agent_registry=j["agent_registry"],
        counter_notice_window_days=j["counter_notice_window_days"],
        putback_after_days=j["putback_after_days"],
        language=j["language"],
        source_layer=layer,
    )


def classify_batch(urls: List[str], whois_map: Optional[Dict[str, str]] = None) -> List[JurisdictionResult]:
    whois_map = whois_map or {}
    out = []
    for u in urls:
        host = _normalize_host(u)
        out.append(classify(u, whois_map.get(host)))
    return out


if __name__ == "__main__":  # pragma: no cover
    import argparse, json
    ap = argparse.ArgumentParser(description="Resolve jurisdiction for infringing URLs")
    ap.add_argument("urls", nargs="+")
    ap.add_argument("--whois-country", default=None)
    a = ap.parse_args()
    for u in a.urls:
        print(json.dumps(classify(u, a.whois_country).to_dict(), ensure_ascii=False, indent=2))
