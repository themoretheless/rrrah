# CLAUDE.md - Skill 172: dmca-takedown-assistant

## Skill Identity
- **Skill Name:** `dmca-takedown-assistant`
- **Tagline:** Copyright Infringement Detection and DMCA Takedown Assistant Across Border Platforms - Digital Copyright Enforcement and DMCA Takedown Automation analysis and decision-support harness.
- **Current Phase:** Phase 5 - Integration and Polish (PRODUCTION READY v1.1.0)
- **Folder:** `D:\972026\172-dmca-takedown-assistant\`

---

## Problem This Skill Solves

This skill provides a structured, evidence-backed analytical workflow for
**Digital Copyright Enforcement and DMCA Takedown Automation**. It gathers
authoritative real-time and reference data, applies recognized domain
methods (perceptual hashing, jurisdiction classification, notice
generation), cross-references academic research, and delivers actionable
outputs that are fully evidenced, risk/limitation-disclosed, and traceable to
authoritative sources - continuously self-improving through an automated
knowledge crawl pipeline.

---

## Harness Flow Summary

```
/dmca-takedown-assistant invoked
|
+- Step 1: sub-gather-requirements   -> Clarify object, constraints, timeframe, inputs, audience, language before any data fetching.
+- Step 2: sub-evidence-collector    -> Fetch authoritative real-time and reference data; capture tamper-evident evidence.
+- Step 3: sub-core-analysis         -> Detect infringement (pHash/dHash/SHA-256), classify jurisdiction, draft notice (G1), record chain of custody (G4).
+- Step 4: sub-knowledge-updater     -> Query SECOND-KNOWLEDGE-BRAIN.md; surface Tier-labeled citations; flag gaps.
+- Step 5: sub-advisor               -> Synthesize into a risk-disclosed conclusion with evidence chain and actions.
+- Step 6: main (quality gate)       -> verify evidence hierarchy, disclosure, output polish; cap verdict on failure.
```

---

## Sub-Skills

| `skills/sub-gather-requirements.md` | Clarify the object of analysis, constraints, timeframe, available inputs, target audience, and language before any data fetching. |
| `skills/sub-evidence-collector.md` | Fetch authoritative real-time and reference data for the object: current status, authoritative documents/standards, and recent developments from domain and academic sources. |
| `skills/sub-core-analysis.md` | Detect cross-border copyright infringement of images/video/IP assets on infringing sites and prepare/send jurisdiction-correct takedown requests per legal procedure, with evidence chain. |
| `skills/sub-knowledge-updater.md` | Query SECOND-KNOWLEDGE-BRAIN.md for authoritative academic and professional evidence; surface citations with tier labels and flag gaps for the crawl pipeline. |
| `skills/sub-advisor.md` | Synthesize all prior analysis into a risk-disclosed conclusion with a full evidence chain and recommended actions. |

---

## Tools Required

- **WebSearch** - live domain news, reports, standards updates
- **WebFetch** - scrape Digital Copyright Enforcement and DMCA Takedown Automation authoritative sources
- **Read / Write** - read SECOND-KNOWLEDGE-BRAIN.md; append knowledge entries
- **Bash** - the Python toolchain (see below)
- **Skill** - invoke sub-skills sequentially through the harness

### Python Toolchain (deterministic, offline-capable)
| File | Purpose |
|------|---------|
| `config/dmca_config.py` | Central config: 10 jurisdictions, 11 platform agents, 6 notice elements, thresholds, crawl targets. |
| `tools/infringement_detector.py` | pHash/dHash/aHash + SHA-256 detection + confidence scoring + video keyframes. |
| `tools/jurisdiction_classifier.py` | ccTLD/WHOIS/Berne jurisdiction resolution (US, EU, UK, DE, FR, JP, VN, BR, CA, AU). |
| `tools/dmca_notice_generator.py` | Jurisdiction-correct takedown notice generation + G1 element validation. |
| `tools/evidence_collector.py` | Fetch + archive with HMAC-SHA256 chain-of-custody sealing (G4). |
| `tools/dmca_cli.py` | Unified CLI: detect, classify, notice, capture, verify, pipeline. |
| `tools/knowledge_updater.py` | Crawl pipeline: latest papers + news -> appends to SECOND-KNOWLEDGE-BRAIN.md. |
| `tools/validate_project.py` | 8-File Contract + toolchain validator. |
| `tools/run_test_scenarios.py --all` | Full structural + content + unit-suite validator. |
| `tools/test_knowledge_updater.py` | Unit tests for the crawl pipeline. |
| `tools/test_dmca_suite.py` | Unit tests for the enforcement toolchain (25 test groups). |

---

## Knowledge Sources

### Domain Authoritative Sources
- WIPO - wipo.int (copyright treaties, Berne Convention, WCT, WPPT)
- US Copyright Office - copyright.gov (DMCA 17 USC 512, directory of agents)
- EU DSM Directive (Art. 17) / E-Commerce Directive
- Lumen Database - lumendatabase.org (takedown archive)
- DMCA.com / takedown templates
- Google DMCA / Transparency Report
- National copyright offices (per-country procedures)

### Academic and Research Sources
- Journal of Intellectual Property Law - Oxford
- International Journal of Law and Information Technology - Springer
- Computer Law and Security Review - Elsevier
- I/S: A Journal of Law and Policy for the Information Society
- Big Data and Society - SAGE
- Semantic Scholar - "DMCA takedown", "copyright detection", "content fingerprinting"

### Academic Crawl Targets
- Semantic Scholar / Google Scholar for "Digital Copyright Enforcement and DMCA Takedown Automation" keyword clusters
- ArXiv categories cs.CR, cs.CY, cs.MM, cs.IR
- Standards bodies and professional associations (see data sources)

---

## Automated Knowledge Update Schedule

```cron
# Weekly academic update (Mondays 8:00 AM)
0 8 * * 1 python D:/972026/172-dmca-takedown-assistant/tools/knowledge_updater.py >> logs/knowledge_update.log 2>&1

# Daily news update (Daily 7:00 AM)
0 7 * * * python D:/972026/172-dmca-takedown-assistant/tools/knowledge_updater.py --news-only >> logs/knowledge_news.log 2>&1
```

Manual: `python tools/knowledge_updater.py --dry-run` | `--keywords "..."` | `--news-only`

---

## Validation and Tests

```bash
python tools/test_knowledge_updater.py     # crawl pipeline unit tests
python tools/test_dmca_suite.py             # enforcement toolchain unit tests
python tools/validate_project.py            # 8-File Contract + toolchain
python tools/run_test_scenarios.py --all    # full structural + unit-suite
```

All four must exit 0 for a production-ready release.

---

## Active Development Tasks

- [x] Phase 0: Architecture and source map (CLAUDE.md, PROJECT-detail.md, PDPT.md)
- [x] Phase 1: Core sub-skills (production-grade, expanded depth)
- [x] Phase 2: Main harness + quality gates + degradation
- [x] Phase 3: Knowledge pipeline + tests + cron (real arXiv + RSS targets)
- [x] Phase 4: Testing and validation (structural + unit suites)
- [x] Phase 5: Integration and polish (PRODUCTION READY v1.1.0)
- [x] Production toolchain: detector, classifier, notice generator, evidence collector, CLI

---

## References

- `PROJECT-detail.md` - full technical specification
- `PROJECT-DEVELOPMENT-PHASE-TRACKING.md` - build roadmap
- `SECOND-KNOWLEDGE-BRAIN.md` - self-improving knowledge base
- `progression.json` - phase completion record
- `LICENSE` - MIT
- `CONTRIBUTING.md` - contribution guide
- `CHANGELOG.md` - version history
- `D:\972026\SKILL-STANDARD.md` - library-wide standard
