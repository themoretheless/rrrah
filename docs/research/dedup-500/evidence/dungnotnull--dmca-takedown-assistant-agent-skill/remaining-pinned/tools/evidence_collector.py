# -*- coding: utf-8 -*-
"""evidence_collector.py

Fetch + archive infringing material with a cryptographic chain of custody,
so a takedown case file can be proven later in court / counter-notice review.

Every captured artifact is stored under ``evidence_store/<case_id>/`` with:
    * the raw bytes (image, HTML, screenshot placeholder)
    * a JSON sidecar recording: source URL, fetch timestamp (UTC), HTTP
      status, response headers, SHA-256 of the bytes, fetch method, and the
      chain-of-custody signature.

The chain-of-custody signature is an HMAC-SHA256 over a canonical
representation of the sidecar so that any tampering after capture is
detectable. The signing key is derived per-case (PBKDF2) from a runtime
secret supplied by the caller; the same key verifies the evidence later.

Live fetching is opt-in: when ``requests`` is unavailable the collector
operates in a degraded "metadata-only" mode and records a limitation flag,
matching the harness degradation Level 2 protocol.
"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import time
from dataclasses import dataclass, field, asdict
from datetime import datetime, timezone
from pathlib import Path
from typing import Dict, List, Optional, Tuple

try:
    import requests
    _HAS_REQUESTS = True
except ImportError:  # pragma: no cover
    _HAS_REQUESTS = False

try:
    from config.dmca_config import (
        AppConfig,
        DEFAULT_CONFIG,
        ensure_dirs,
    )
except ImportError:  # pragma: no cover
    import sys
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    from config.dmca_config import AppConfig, DEFAULT_CONFIG, ensure_dirs


def _utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _utc_now() -> datetime:
    return datetime.now(timezone.utc).replace(tzinfo=None)


@dataclass
class EvidenceRecord:
    case_id: str
    url: str
    method: str                   # http_get / metadata_only / manual
    fetched_at_utc: str
    http_status: Optional[int]
    content_type: Optional[str]
    byte_count: int
    sha256: str
    local_path: str
    headers: Dict[str, str] = field(default_factory=dict)
    limitations: List[str] = field(default_factory=list)
    custody_signature: str = ""

    def to_dict(self) -> Dict[str, object]:
        return asdict(self)

    def to_canonical(self) -> bytes:
        """Canonical bytes used for the custody signature (deterministic JSON)."""
        payload = {k: v for k, v in asdict(self).items() if k != "custody_signature"}
        return json.dumps(payload, sort_keys=True, ensure_ascii=False).encode("utf-8")


def _derive_key(secret: str, case_id: str) -> bytes:
    """PBKDF2-HMAC-SHA256 key derived per-case from the runtime secret."""
    return hashlib.pbkdf2_hmac("sha256", secret.encode("utf-8"),
                              case_id.encode("utf-8"), iterations=100_000, dklen=32)


def sign(record: EvidenceRecord, secret: str) -> str:
    key = _derive_key(secret, record.case_id)
    return hmac.new(key, record.to_canonical(), hashlib.sha256).hexdigest()


def verify(record: EvidenceRecord, secret: str) -> bool:
    expected = sign(record, secret)
    return hmac.compare_digest(expected, record.custody_signature)


@dataclass
class CaseFile:
    case_id: str
    created_at_utc: str
    records: List[EvidenceRecord] = field(default_factory=list)
    chain_hash: str = ""           # cumulative hash linking all records in order

    def to_dict(self) -> Dict[str, object]:
        return {
            "case_id": self.case_id,
            "created_at_utc": self.created_at_utc,
            "record_count": len(self.records),
            "chain_hash": self.chain_hash,
            "records": [r.to_dict() for r in self.records],
        }


class EvidenceCollector:
    """Collect, store, and seal evidence with a verifiable chain of custody."""

    def __init__(self, config: Optional[AppConfig] = None,
                 custody_secret: Optional[str] = None) -> None:
        self.cfg = config or DEFAULT_CONFIG
        ensure_dirs()
        self.cfg.evidence_store.mkdir(parents=True, exist_ok=True)
        self.custody_secret = custody_secret or os.environ.get("DMCA_CUSTODY_SECRET", "dev-secret-CHANGE-ME")

    # ------------------------------------------------------------------
    # Case management
    # ------------------------------------------------------------------
    def new_case(self, case_id: Optional[str] = None) -> CaseFile:
        case_id = case_id or "case-" + datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S")
        cf = CaseFile(case_id=case_id, created_at_utc=_utc_now_iso())
        self._case_dir(case_id).mkdir(parents=True, exist_ok=True)
        return cf

    def save_case(self, case: CaseFile) -> Path:
        d = self._case_dir(case.case_id)
        d.mkdir(parents=True, exist_ok=True)
        case.chain_hash = self._compute_chain_hash(case)
        p = d / "case.json"
        p.write_text(json.dumps(case.to_dict(), indent=2, ensure_ascii=False), encoding="utf-8")
        return p

    def load_case(self, case_id: str) -> Optional[CaseFile]:
        p = self._case_dir(case_id) / "case.json"
        if not p.exists():
            return None
        data = json.loads(p.read_text(encoding="utf-8"))
        recs = []
        for r in data.get("records", []):
            rec = EvidenceRecord(**r)
            recs.append(rec)
        return CaseFile(case_id=data["case_id"], created_at_utc=data["created_at_utc"],
                        records=recs, chain_hash=data.get("chain_hash", ""))

    def _case_dir(self, case_id: str) -> Path:
        return self.cfg.evidence_store / case_id

    # ------------------------------------------------------------------
    # Capture
    # ------------------------------------------------------------------
    def capture(self, case: CaseFile, url: str, method: str = "auto",
                manual_bytes: Optional[bytes] = None) -> EvidenceRecord:
        """Capture a single artifact and append it to the case.

        Args:
            case: the case to append to.
            url: the source URL of the artifact.
            method: "auto" (try HTTP), "metadata_only" (no body), or "manual"
                (caller supplies bytes).
            manual_bytes: raw bytes when method == "manual".
        """
        case_id = case.case_id
        d = self._case_dir(case_id)
        d.mkdir(parents=True, exist_ok=True)

        if method == "manual":
            data = manual_bytes or b""
            return self._record(case, url, "manual", None, None, {}, data)

        if method == "metadata_only" or not _HAS_REQUESTS:
            rec = EvidenceRecord(
                case_id=case_id, url=url, method="metadata_only",
                fetched_at_utc=_utc_now_iso(), http_status=None,
                content_type=None, byte_count=0, sha256="",
                local_path="", headers={}, limitations=["metadata-only capture (no body)"],
            )
            rec.custody_signature = sign(rec, self.custody_secret)
            case.records.append(rec)
            return rec

        return self._http_capture(case, url)

    def _http_capture(self, case: CaseFile, url: str) -> EvidenceRecord:
        case_id = case.case_id
        d = self._case_dir(case_id)
        try:
            resp = requests.get(url, timeout=self.cfg.request_timeout_s,
                                headers={"User-Agent": self.cfg.user_agent}, stream=True)
            data = resp.content
            headers = {k: v for k, v in resp.headers.items()
                       if k.lower() in {"content-type", "content-length", "date", "server", "last-modified"}}
            content_type = headers.get("content-type")
            ext = self._ext_for(content_type, url)
            fname = hashlib.sha256(url.encode("utf-8")).hexdigest()[:16] + ext
            (d / fname).write_bytes(data)
            return self._record(case, url, "http_get", resp.status_code, content_type,
                                headers, data, local_path=str(d / fname))
        except Exception as ex:  # pragma: no cover - network failures
            rec = EvidenceRecord(
                case_id=case_id, url=url, method="http_get",
                fetched_at_utc=_utc_now_iso(), http_status=None,
                content_type=None, byte_count=0, sha256="",
                local_path="", headers={}, limitations=[f"capture failed: {ex}"],
            )
            rec.custody_signature = sign(rec, self.custody_secret)
            case.records.append(rec)
            return rec

    def _record(self, case: CaseFile, url: str, method: str,
                status: Optional[int], content_type: Optional[str],
                headers: Dict[str, str], data: bytes,
                local_path: str = "") -> EvidenceRecord:
        case_id = case.case_id
        sha = hashlib.sha256(data).hexdigest() if data else ""
        rec = EvidenceRecord(
            case_id=case_id, url=url, method=method, fetched_at_utc=_utc_now_iso(),
            http_status=status, content_type=content_type,
            byte_count=len(data), sha256=sha, local_path=local_path,
            headers=headers,
        )
        rec.custody_signature = sign(rec, self.custody_secret)
        case.records.append(rec)
        return rec

    @staticmethod
    def _ext_for(content_type: Optional[str], url: str) -> str:
        ct = (content_type or "").lower()
        if "png" in ct: return ".png"
        if "jpeg" in ct or "jpg" in ct: return ".jpg"
        if "gif" in ct: return ".gif"
        if "pdf" in ct: return ".pdf"
        if "html" in ct: return ".html"
        low = url.lower().split("?")[0]
        if "." in low:
            return "." + low.rsplit(".", 1)[-1][:5]
        return ".bin"

    # ------------------------------------------------------------------
    # Chain of custody
    # ------------------------------------------------------------------
    def _compute_chain_hash(self, case: CaseFile) -> str:
        h = ""
        for r in case.records:
            h = hashlib.sha256((h + r.custody_signature).encode("utf-8")).hexdigest()
        return h

    def verify_case(self, case: CaseFile) -> Tuple[bool, List[str]]:
        """Verify every record's custody signature + the cumulative chain hash."""
        problems: List[str] = []
        for i, r in enumerate(case.records):
            if not verify(r, self.custody_secret):
                problems.append(f"record {i} ({r.url}) custody signature invalid")
        recomputed = self._compute_chain_hash(case)
        if case.chain_hash and recomputed != case.chain_hash:
            problems.append("chain hash mismatch; case may have been tampered")
        return (not problems), problems


if __name__ == "__main__":  # pragma: no cover
    import argparse
    ap = argparse.ArgumentParser(description="Evidence collector with chain of custody")
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("capture")
    c.add_argument("urls", nargs="+")
    c.add_argument("--case-id", default=None)
    v = sub.add_parser("verify")
    v.add_argument("case_id")
    a = ap.parse_args()
    ec = EvidenceCollector()
    if a.cmd == "capture":
        cf = ec.new_case(a.case_id)
        for u in a.urls:
            ec.capture(cf, u)
        p = ec.save_case(cf)
        print(f"saved case {cf.case_id} -> {p} ({len(cf.records)} records)")
    else:
        cf = ec.load_case(a.case_id)
        if cf is None:
            print("case not found")
        else:
            ok, problems = ec.verify_case(cf)
            print(("VERIFIED" if ok else "FAILED") + " " + "; ".join(problems))
