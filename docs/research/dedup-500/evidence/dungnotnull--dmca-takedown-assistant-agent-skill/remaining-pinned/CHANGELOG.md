# CHANGELOG.md - dmca-takedown-assistant

All notable changes to this project are documented in this file. The format
is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the
project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.1.0] - 2026-07-11

### Added
- Production Python toolchain for deterministic, offline DMCA work:
  - `tools/jurisdiction_classifier.py` - ccTLD/WHOIS/Berne fallback jurisdiction resolution for US, EU, UK, DE, FR, JP, VN, BR, CA, AU.
  - `tools/infringement_detector.py` - perceptual hashing (pHash DCT, dHash, aHash) + SHA-256 exact match + Hamming-distance confidence scoring + video keyframe matching.
  - `tools/dmca_notice_generator.py` - jurisdiction-correct takedown notice generation with 17 USC 512(c)(3)(A) element enforcement (gate G1).
  - `tools/evidence_collector.py` - fetch + archive with HMAC-SHA256 chain-of-custody sealing and tamper verification (gate G4).
  - `tools/dmca_cli.py` - unified CLI: `detect`, `classify`, `notice`, `capture`, `verify`, `pipeline`.
  - `tools/validate_project.py` - 8-File Contract + toolchain validator.
  - `tools/test_dmca_suite.py` - 25-test-group offline unit suite (jurisdiction, detector, notice, evidence, CLI, config).
- `config/dmca_config.py` - central declarative configuration: 10 jurisdictions, 11 platform agents, 6 notice elements, detection thresholds, crawl config with real arXiv categories and RSS feeds.
- `LICENSE` (MIT), `CONTRIBUTING.md`, `CHANGELOG.md`, `progression.json`.

### Changed
- `tools/knowledge_updater.py` now sources config from `config.dmca_config.KNOWLEDGE_CONFIG` with real arXiv categories (`cs.CR`, `cs.CY`, `cs.MM`, `cs.IR`) and five real RSS feeds (WIPO, US Copyright Office, EFF, Lumen, AIP).
- `tools/test_knowledge_updater.py` expanded with dedup-on-append and config-target tests.
- `tools/run_test_scenarios.py` now validates the new toolchain surface and supports `--all` to run all unit suites; validator checks `LICENSE`.
- Expanded all five sub-skill markdown files and `skills/main.md` with deeper real domain content (Berne/DMCA/DSM, detection methods, counter-notice flow, evidence chain).
- `SECOND-KNOWLEDGE-BRAIN.md` expanded to 8+ DOI-cited references across all four tiers.

### Fixed
- Deterministic, side-effect-free core modules (no network in jurisdiction/detector/notice modules).
- Tamper-evident evidence storage with per-record + cumulative chain hash.

## [1.0.0] - 2026-07-10

### Added
- Initial production-ready release: 5 sub-skills, main harness with 10 quality gates, graceful-degradation protocol, language pre-flight, error-recovery table.
- `SECOND-KNOWLEDGE-BRAIN.md` knowledge base seeded with 4 DOI-cited references.
- 5 end-to-end test scenarios covering all verdict categories and degradation levels.
