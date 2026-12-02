# -*- coding: utf-8 -*-
"""run_test_scenarios.py - Skill 172: dmca-takedown-assistant

Production-grade structural & content validator + scenario harness.

Verifies the 8-File Contract, sub-skill content, knowledge base, test
scenarios, quality-gate coverage, the new Python toolchain (jurisdiction
classifier, infringement detector, notice generator, evidence collector,
CLI), and runs the offline unit-test suites when --all is supplied.

Exit code 0 = all checks pass, non-zero = failures.

Usage:
    python tools/run_test_scenarios.py            # structural + content
    python tools/run_test_scenarios.py --all      # also run unit-test suites
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKILLS = ROOT / "skills"

GATES = ["U1", "U2", "U3", "U4", "U5", "U6", "G1", "G2", "G3", "G4"]
DOMAIN_GATES = [
    {"id": "G1", "check": "Takedown notice contains all legally required elements (work ID, location, good faith, signature/perjury clause)", "fix": "Complete notice elements"},
    {"id": "G2", "check": "Jurisdiction/procedure correctly identified (DMCA/EU DSM/national)", "fix": "Re-classify jurisdiction"},
    {"id": "G3", "check": "Infringement detection method documented (fingerprint match / watermark)", "fix": "Document detection method"},
    {"id": "G4", "check": "Delivery & chain of custody recorded; counter-notice process defined", "fix": "Add delivery + counter-notice process"},
]
VERDICTS = ["Takedown Ready", "Partial (some jurisdictions)", "Insufficient Evidence", "Inconclusive"]

checks_passed = 0
checks_failed = 0
failures = []


def ok(label, detail=""):
    global checks_passed
    checks_passed += 1


def fail(label, detail=""):
    global checks_failed
    checks_failed += 1
    failures.append(f"{label}: {detail}")


def require(cond, label, detail=""):
    (ok if cond else fail)(label, detail)


def read(p):
    p = Path(p)
    return p.read_text(encoding="utf-8") if p.exists() else ""


def main():
    ap = argparse.ArgumentParser(description="DMCA skill structural + scenario validator")
    ap.add_argument("--all", action="store_true",
                    help="also run offline unit-test suites (knowledge_updater + dmca suite)")
    args = ap.parse_args()

    # ---- 1. File structure ----
    REQUIRED = ["CLAUDE.md", "PROJECT-detail.md", "PROJECT-DEVELOPMENT-PHASE-TRACKING.md",
                "README.md", "SECOND-KNOWLEDGE-BRAIN.md", "skills/main.md",
                "tools/knowledge_updater.py", "tools/test_knowledge_updater.py",
                "tools/run_test_scenarios.py", "tests/test-scenarios.md",
                "tests/TEST_RESULTS.md", "LICENSE"]
    for f in REQUIRED:
        require((ROOT / f).exists(), f"file present: {f}")

    EXTRA = ["config/dmca_config.py", "tools/jurisdiction_classifier.py",
             "tools/infringement_detector.py", "tools/dmca_notice_generator.py",
             "tools/evidence_collector.py", "tools/validate_project.py",
             "tools/dmca_cli.py", "tools/test_dmca_suite.py",
             "CONTRIBUTING.md", "CHANGELOG.md"]
    for f in EXTRA:
        require((ROOT / f).exists(), f"file present: {f}")

    subs = sorted(SKILLS.glob("sub-*.md"))
    require(len(subs) >= 5, "at least 5 sub-skills", f"found {len(subs)}")
    expected_subs = {"sub-gather-requirements", "sub-evidence-collector",
                    "sub-core-analysis", "sub-knowledge-updater", "sub-advisor"}
    got_subs = {s.stem for s in subs}
    require(got_subs == expected_subs, "sub-skill set", f"got {got_subs}")

    # ---- 2. Frontmatter + sections ----
    FM = re.compile(r"^---\s*\n(.*?\n)---", re.S)
    for s in subs:
        txt = read(s)
        m = FM.search(txt)
        require(bool(m), f"{s.name}: frontmatter")
        if m:
            require("name:" in m.group(1) and "description:" in m.group(1), f"{s.name}: name+description")
        for sec in ["Role & Persona", "Workflow", "Output Format", "Quality Gates"]:
            require(sec in txt, f"{s.name}: section {sec}")

    main_txt = read(ROOT / "skills/main.md")
    for sec in ["Role & Persona", "Quality Gates", "Graceful Degradation",
                "Harness Execution Protocol", "Pre-Flight"]:
        require(sec in main_txt, f"main.md: section {sec}")
    require("limitation" in main_txt.lower(), "main.md: limitation banner")

    # ---- 3. Quality gate coverage ----
    for g in GATES:
        require(g in main_txt, f"main.md: gate {g} present")
    adv = read(ROOT / "skills/sub-advisor.md") if (ROOT / "skills/sub-advisor.md").exists() else ""
    for v in VERDICTS:
        require(v in adv or v in main_txt, f"advisor/verdict {v} present")

    # ---- 4. Knowledge base ----
    brain = read(ROOT / "SECOND-KNOWLEDGE-BRAIN.md")
    require("Tier 1" in brain and "Tier 4" in brain, "brain: evidence hierarchy tiers")
    dois = re.findall(r"10\.\d{4,9}/[^\s|)]+", brain)
    require(len(dois) >= 4, "brain: >=4 DOI-cited references", f"found {len(dois)}")
    require("## 4. Authoritative Data Sources" in brain, "brain: data sources section")
    require("## 6. Self-Update Protocol" in brain, "brain: self-update protocol")

    # ---- 5. test-scenarios ----
    sc = read(ROOT / "tests/test-scenarios.md")
    require(sc.count("Scenario") >= 5, "scenarios: >=5", f"found {sc.count('Scenario')}")
    require("degraded" in sc.lower() or "missing" in sc.lower(), "scenarios: degraded case")
    require("conflict" in sc.lower() or "compare" in sc.lower() or "comparison" in sc.lower(),
            "scenarios: comparison/conflict case")
    for g in ["G1", "G2", "G3", "G4"]:
        require(g in sc, f"scenarios: gate {g} referenced")

    # ---- 6. knowledge_updater.py ----
    ku = read(ROOT / "tools/knowledge_updater.py")
    require("KNOWLEDGE_CONFIG" in ku, "knowledge_updater: KNOWLEDGE_CONFIG")
    require("sha256" in ku, "knowledge_updater: SHA256 dedup")
    require("score_entry" in ku, "knowledge_updater: scoring")
    require("--dry-run" in ku, "knowledge_updater: dry-run flag")

    # ---- 7. New toolchain surface ----
    for mod, expected in [
        ("tools/jurisdiction_classifier.py", ["def classify(", "JurisdictionResult", "host_to_registrable_domain"]),
        ("tools/infringement_detector.py", ["def phash(", "def dhash(", "def ahash(", "def match(", "sha256"]),
        ("tools/dmca_notice_generator.py", ["def generate(", "NOTICE_ELEMENTS", "NoticeInput", "perjury"]),
        ("tools/evidence_collector.py", ["class EvidenceCollector", "def sign(", "def verify(", "chain_hash"]),
        ("tools/dmca_cli.py", ["def cmd_pipeline", "def cmd_detect", "def cmd_classify", "def cmd_notice"]),
        ("config/dmca_config.py", ["JURISDICTIONS", "PLATFORM_AGENTS", "NOTICE_ELEMENTS", "VERDICTS"]),
    ]:
        txt = read(ROOT / mod)
        for sym in expected:
            require(sym in txt, f"{mod}: {sym}")

    # ---- 8. PDPT + README + PROJECT-detail ----
    pdpt = read(ROOT / "PROJECT-DEVELOPMENT-PHASE-TRACKING.md")
    require("100%" in pdpt, "PDPT: 100% markers")
    require("Phase 5" in pdpt, "PDPT: Phase 5")
    readme = read(ROOT / "README.md")
    require("Usage" in readme, "README: usage")
    pd = read(ROOT / "PROJECT-detail.md")
    require("Idea (Vietnamese)" in pd, "PROJECT-detail: Idea (Vietnamese)")
    require("Harness Architecture" in pd, "PROJECT-detail: harness architecture")

    # ---- 9. License ----
    lic = read(ROOT / "LICENSE")
    require("MIT" in lic, "LICENSE: MIT")
    require("Copyright" in lic, "LICENSE: copyright line")

    # ---- 10. Run unit suites when --all ----
    if args.all:
        for script in ["tools/test_knowledge_updater.py", "tools/test_dmca_suite.py",
                       "tools/validate_project.py"]:
            r = subprocess.run([sys.executable, str(ROOT / script)],
                               capture_output=True, text=True)
            require(r.returncode == 0, f"suite {script} exit 0",
                    f"rc={r.returncode}\n{r.stdout[-400:]}\n{r.stderr[-400:]}")

    total = checks_passed + checks_failed
    print(f"[run_test_scenarios] {checks_passed}/{total} checks passed")
    if failures:
        for f in failures:
            print("  - FAIL " + f)
        sys.exit(1)
    print("[OK] all checks passed")
    sys.exit(0)


if __name__ == "__main__":
    main()
