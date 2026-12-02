# -*- coding: utf-8 -*-
"""dmca_cli.py

Unified command-line orchestrator for the dmca-takedown-assistant skill.

Subcommands:
    detect        Compute perceptual + exact hashes for an asset and (optionally)
                  match it against a candidate / corpus.
    classify       Resolve the legal jurisdiction for one or more URLs.
    notice         Generate a jurisdiction-correct takedown notice from a JSON
                  spec file. Validates the G1 element checklist.
    capture        Fetch + archive infringing material with a verifiable chain
                  of custody into evidence_store/<case_id>/.
    verify         Verify the custody signatures + chain hash of a saved case.
    pipeline       Run detect -> classify -> notice -> capture end-to-end from
                  a single JSON case spec.

The CLI is intentionally dependency-light (stdlib only) except for the
heavy lifting delegated to the existing modules. It is the production entry
point that the skill's markdown harness references for deterministic, offline
work (e.g. evidence sealing) while live web gathering remains in the LLM
harness via WebSearch/WebFetch.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Dict, List

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from config.dmca_config import DEFAULT_CONFIG, VERDICTS
from tools.jurisdiction_classifier import classify as jx_classify
from tools.infringement_detector import (
    hash_file, hash_bytes, match, match_against_corpus, HashResult,
)
from tools.dmca_notice_generator import generate as gen_notice, NoticeInput
from tools.evidence_collector import EvidenceCollector


def _load_json(path: str) -> Dict:
    return json.loads(Path(path).read_text(encoding="utf-8"))


def cmd_detect(args: argparse.Namespace) -> int:
    if not args.query:
        raise SystemExit("--query is required for detect")
    q = hash_file(args.query, args.query)
    out: Dict = {"query": q.to_dict()}
    if args.candidate:
        c = hash_file(args.candidate, args.candidate)
        out["match"] = match(q, c).to_dict()
    if args.corpus_dir:
        corpus: List[HashResult] = []
        for p in sorted(Path(args.corpus_dir).glob("*")):
            if p.is_file() and p.suffix.lower() in {".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp"}:
                corpus.append(hash_file(str(p), str(p)))
        out["corpus_matches"] = [m.to_dict() for m in match_against_corpus(q, corpus)]
    print(json.dumps(out, indent=2, ensure_ascii=False))
    return 0


def cmd_classify(args: argparse.Namespace) -> int:
    results = []
    for u in args.urls:
        results.append(jx_classify(u, args.whois_country).to_dict())
    print(json.dumps(results, indent=2, ensure_ascii=False))
    return 0


def cmd_notice(args: argparse.Namespace) -> int:
    spec = _load_json(args.spec)
    ni = NoticeInput(**{k: v for k, v in spec.items() if k in NoticeInput.__dataclass_fields__})
    notice = gen_notice(ni)
    print(json.dumps(notice.to_dict(), indent=2, ensure_ascii=False))
    return 0 if notice.validation.passed else 2


def cmd_capture(args: argparse.Namespace) -> int:
    ec = EvidenceCollector()
    cf = ec.new_case(args.case_id)
    for u in args.urls:
        ec.capture(cf, u, method=args.method)
    p = ec.save_case(cf)
    print(json.dumps({"case_id": cf.case_id, "saved_to": str(p),
                      "records": len(cf.records)}, indent=2))
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    ec = EvidenceCollector()
    cf = ec.load_case(args.case_id)
    if cf is None:
        print(json.dumps({"error": "case not found", "case_id": args.case_id}))
        return 1
    ok, problems = ec.verify_case(cf)
    print(json.dumps({"case_id": cf.case_id, "verified": ok,
                      "problems": problems}, indent=2))
    return 0 if ok else 1


def cmd_pipeline(args: argparse.Namespace) -> int:
    spec = _load_json(args.spec)
    # 1. detect
    detection = {}
    if spec.get("asset_path") and spec.get("candidate_path"):
        q = hash_file(spec["asset_path"], spec["asset_path"])
        c = hash_file(spec["candidate_path"], spec["candidate_path"])
        detection = match(q, c).to_dict()
    elif spec.get("asset_path") and spec.get("corpus_dir"):
        q = hash_file(spec["asset_path"], spec["asset_path"])
        corpus = [hash_file(str(p), str(p)) for p in sorted(Path(spec["corpus_dir"]).glob("*"))
                  if p.is_file() and p.suffix.lower() in {".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp"}]
        matches = match_against_corpus(q, corpus)
        detection = {"matches": [m.to_dict() for m in matches]}

    # 2. classify
    urls = spec.get("infringing_urls", [])
    jurisdictions = [jx_classify(u).to_dict() for u in urls]

    # 3. notice
    notice_spec = spec.get("notice", {})
    ni = NoticeInput(**{k: v for k, v in notice_spec.items() if k in NoticeInput.__dataclass_fields__})
    notice = gen_notice(ni)

    # 4. capture (optional)
    case_summary = None
    if spec.get("capture"):
        ec = EvidenceCollector()
        cf = ec.new_case(spec.get("case_id"))
        for u in urls:
            ec.capture(cf, u)
        p = ec.save_case(cf)
        case_summary = {"case_id": cf.case_id, "saved_to": str(p), "records": len(cf.records)}

    print(json.dumps({
        "detection": detection,
        "jurisdictions": jurisdictions,
        "notice": notice.to_dict(),
        "evidence_case": case_summary,
        "verdicts_available": list(VERDICTS),
    }, indent=2, ensure_ascii=False))
    return 0 if notice.validation.passed else 2


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="dmca", description="DMCA takedown assistant CLI")
    sub = ap.add_subparsers(dest="cmd", required=True)

    d = sub.add_parser("detect", help="perceptual-hash detection / matching")
    d.add_argument("--query", help="path to the copyrighted asset (image)")
    d.add_argument("--candidate", help="path to a suspected copy to match against")
    d.add_argument("--corpus-dir", help="directory of candidate assets to match against")
    d.set_defaults(func=cmd_detect)

    c = sub.add_parser("classify", help="resolve jurisdiction for URLs")
    c.add_argument("urls", nargs="+")
    c.add_argument("--whois-country", default=None)
    c.set_defaults(func=cmd_classify)

    n = sub.add_parser("notice", help="generate a takedown notice from a JSON spec")
    n.add_argument("spec")
    n.set_defaults(func=cmd_notice)

    cap = sub.add_parser("capture", help="fetch + archive evidence with chain of custody")
    cap.add_argument("urls", nargs="+")
    cap.add_argument("--case-id", default=None)
    cap.add_argument("--method", default="auto", choices=["auto", "metadata_only", "manual"])
    cap.set_defaults(func=cmd_capture)

    v = sub.add_parser("verify", help="verify a saved evidence case")
    v.add_argument("case_id")
    v.set_defaults(func=cmd_verify)

    pp = sub.add_parser("pipeline", help="end-to-end detect->classify->notice->capture")
    pp.add_argument("spec")
    pp.set_defaults(func=cmd_pipeline)

    return ap


def main(argv: List[str] = None) -> int:
    ap = build_parser()
    args = ap.parse_args(argv)
    try:
        return args.func(args)
    except SystemExit:
        raise
    except Exception as ex:
        print(json.dumps({"error": str(ex), "type": type(ex).__name__}), file=sys.stderr)
        return 1


if __name__ == "__main__":  # pragma: no cover
    sys.exit(main())
