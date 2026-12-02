# -*- coding: utf-8 -*-
"""validate_project.py

8-File Contract validator for the dmca-takedown-assistant skill.

Verifies that every contract artifact is present, UTF-8, has the required
frontmatter / sections, and that the supporting Python toolchain imports
cleanly and exposes the expected public surface. Exit code 0 = pass.
"""
from __future__ import annotations

import importlib.util
import re
import sys
from pathlib import Path
from typing import Callable, List, Tuple

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

REQUIRED_FILES = [
    "CLAUDE.md",
    "PROJECT-detail.md",
    "PROJECT-DEVELOPMENT-PHASE-TRACKING.md",
    "README.md",
    "SECOND-KNOWLEDGE-BRAIN.md",
    "skills/main.md",
    "skills/sub-gather-requirements.md",
    "skills/sub-evidence-collector.md",
    "skills/sub-core-analysis.md",
    "skills/sub-knowledge-updater.md",
    "skills/sub-advisor.md",
    "tools/knowledge_updater.py",
    "tools/test_knowledge_updater.py",
    "tools/run_test_scenarios.py",
    "tests/test-scenarios.md",
    "tests/TEST_RESULTS.md",
    "LICENSE",
]

EXTRA_FILES = [
    "config/dmca_config.py",
    "tools/jurisdiction_classifier.py",
    "tools/infringement_detector.py",
    "tools/dmca_notice_generator.py",
    "tools/evidence_collector.py",
    "tools/validate_project.py",
    "tools/dmca_cli.py",
    "tools/test_dmca_suite.py",
]

SUBSKILLS = [
    "sub-gather-requirements", "sub-evidence-collector", "sub-core-analysis",
    "sub-knowledge-updater", "sub-advisor",
]

MAIN_SECTIONS = ["Role & Persona", "Quality Gates", "Graceful Degradation",
                 "Harness Execution Protocol", "Pre-Flight"]
SUB_SECTIONS = ["Role & Persona", "Workflow", "Output Format", "Quality Gates"]

passed = 0
failed = 0
failures: List[str] = []


def require(cond: bool, label: str, detail: str = "") -> None:
    global passed, failed
    if cond:
        passed += 1
    else:
        failed += 1
        failures.append(f"{label}: {detail}")


def read(p: Path) -> str:
    return p.read_text(encoding="utf-8") if p.exists() else ""


FM = re.compile(r"^---\s*\n(.*?\n)---", re.S)


def main() -> int:
    global passed, failed
    # ---- file presence ----
    for f in REQUIRED_FILES + EXTRA_FILES:
        require((ROOT / f).exists(), f"file present: {f}")

    # ---- UTF-8 roundtrip ----
    for f in REQUIRED_FILES + EXTRA_FILES:
        p = ROOT / f
        if p.suffix in {".md", ".py"}:
            try:
                p.read_text(encoding="utf-8")
            except Exception as ex:
                require(False, f"utf-8: {f}", str(ex))

    # ---- sub-skill frontmatter + sections ----
    for s in SUBSKILLS:
        p = ROOT / "skills" / f"{s}.md"
        txt = read(p)
        m = FM.search(txt)
        require(bool(m), f"{s}: frontmatter")
        if m:
            require("name:" in m.group(1) and "description:" in m.group(1),
                    f"{s}: name+description")
        for sec in SUB_SECTIONS:
            require(sec in txt, f"{s}: section {sec}")

    # ---- main.md sections ----
    main_txt = read(ROOT / "skills/main.md")
    for sec in MAIN_SECTIONS:
        require(sec in main_txt, f"main.md: section {sec}")
    require("limitation" in main_txt.lower(), "main.md: limitation banner")
    for g in ["U1", "U2", "U3", "U4", "U5", "U6", "G1", "G2", "G3", "G4"]:
        require(g in main_txt, f"main.md: gate {g}")

    # ---- knowledge base ----
    brain = read(ROOT / "SECOND-KNOWLEDGE-BRAIN.md")
    require("Tier 1" in brain and "Tier 4" in brain, "brain: evidence hierarchy")
    dois = re.findall(r"10\.\d{4,9}/[^\s|)]+", brain)
    require(len(dois) >= 4, f"brain: >=4 DOIs", f"found {len(dois)}")
    require("## 4. Authoritative Data Sources" in brain, "brain: data sources")
    require("## 6. Self-Update Protocol" in brain, "brain: self-update")

    # ---- python modules import cleanly ----
    for mod_name, mod_path in [
        ("config.dmca_config", "config/dmca_config.py"),
        ("tools.jurisdiction_classifier", "tools/jurisdiction_classifier.py"),
        ("tools.infringement_detector", "tools/infringement_detector.py"),
        ("tools.dmca_notice_generator", "tools/dmca_notice_generator.py"),
        ("tools.evidence_collector", "tools/evidence_collector.py"),
        ("tools.knowledge_updater", "tools/knowledge_updater.py"),
    ]:
        try:
            importlib.import_module(mod_name)
            passed += 1
        except Exception as ex:
            require(False, f"import: {mod_name}", str(ex))

    # ---- config integrity ----
    from config.dmca_config import (
        JURISDICTIONS, NOTICE_ELEMENTS, PLATFORM_AGENTS, VERDICTS, KNOWLEDGE_CONFIG,
    )
    require(len(JURISDICTIONS) >= 8, "config: >=8 jurisdictions",
            f"got {len(JURISDICTIONS)}")
    require(len(NOTICE_ELEMENTS) == 6, "config: 6 notice elements",
            f"got {len(NOTICE_ELEMENTS)}")
    require(len(PLATFORM_AGENTS) >= 8, "config: >=8 platform agents",
            f"got {len(PLATFORM_AGENTS)}")
    require(len(VERDICTS) == 4, "config: 4 verdicts", f"got {len(VERDICTS)}")
    require(len(KNOWLEDGE_CONFIG["arxiv_categories"]) >= 1, "config: arxiv categories")
    require(len(KNOWLEDGE_CONFIG["rss_feeds"]) >= 3, "config: rss feeds",
            f"got {len(KNOWLEDGE_CONFIG['rss_feeds'])}")

    # ---- report ----
    total = passed + failed
    print(f"[validate_project] {passed}/{total} checks passed")
    if failures:
        for f in failures:
            print("  - FAIL " + f)
        return 1
    print("[OK] 8-File Contract + toolchain validated")
    return 0


if __name__ == "__main__":
    sys.exit(main())
