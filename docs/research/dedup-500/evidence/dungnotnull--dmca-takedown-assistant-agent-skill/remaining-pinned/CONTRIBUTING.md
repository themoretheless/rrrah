# CONTRIBUTING.md - dmca-takedown-assistant

Thank you for your interest in improving **dmca-takedown-assistant**! This
project is a production-grade, open-source skill for cross-border copyright
infringement detection and DMCA takedown automation. We welcome contributions
of all sizes: bug reports, new jurisdiction templates, detection algorithm
improvements, documentation, and tests.

## Code of Conduct

Be respectful, constructive, and assume good intent. Copyright law is a
sensitive domain - discuss legal reasoning in evidence-backed terms and
always cite the statute, treaty, or case you reference.

## How to Contribute

1. **Fork & branch.** Create a feature branch off `main`:
   `git checkout -b feat/<short-description>`.
2. **Discuss first for large changes.** Open an issue describing the change
   before investing in code, especially for jurisdiction-template changes
   that affect notice legal wording.
3. **Write real code.** No placeholder/commented-out code. Every new Python
   function must have a working implementation and at least one unit test.
4. **Keep dependencies light.** Prefer the standard library; add a third
   dependency only when it materially improves correctness or maintainability.
5. **Update the knowledge base via the pipeline.** Never hand-edit
   `SECOND-KNOWLEDGE-BRAIN.md` Section 7 - run
   `python tools/knowledge_updater.py --dry-run` first to preview.
6. **Run the validators before opening a PR:**

   ```bash
   python tools/test_knowledge_updater.py
   python tools/test_dmca_suite.py
   python tools/validate_project.py
   python tools/run_test_scenarios.py --all
   ```

   All four must exit `0`.

## Coding Standards

- Python 3.11+. Type-hint public functions (`from __future__ import annotations`).
- 4-space indent, UTF-8, LF endings. Markdown files are UTF-8 no-BOM.
- Functions perform **no** network access in unit-tested modules; pass results
  in from the CLI / evidence layer so the core stays deterministic.
- Evidence/custody operations must be idempotent and side-effect-free on
  verification.
- New notice elements must be added to `config/dmca_config.py:NOTICE_ELEMENTS`
  and enforced by the `dmca_notice_generator.validate()` checklist (gate G1).

## Adding a Jurisdiction

1. Add an entry to `JURISDICTIONS` in `config/dmca_config.py` with `regime`,
   `agent_registry`, `counter_notice_window_days`, `putback_after_days`,
   `language`.
2. Map country codes (`COUNTRY_TO_JURISDICTION`) and ccTLDs
   (`CCTLD_TO_JURISDICTION`) to the new key.
3. If the perjury statement language differs, add it to `_PERJURY_STATEMENTS`
   in `tools/dmca_notice_generator.py`.
4. Add a unit test in `tools/test_dmca_suite.py` exercising the new jurisdiction.

## Adding a Platform Designated Agent

Add a static entry to `PLATFORM_AGENTS` in `config/dmca_config.py` using only
publicly documented contact information. Live lookups remain the
responsibility of `tools/evidence_collector.py`.

## Reporting Security / Legal Issues

Do not include real complainant PII in issues. If you find a notice-template
bug that could affect legal validity, mark the issue **[LEGAL]** and describe
which required element is missing.

## License

By contributing you agree your contributions are licensed under the MIT
License, as described in `LICENSE`.
