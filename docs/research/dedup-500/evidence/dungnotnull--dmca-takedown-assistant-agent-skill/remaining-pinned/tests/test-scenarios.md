# test-scenarios.md - Skill 172: dmca-takedown-assistant

Six concrete end-to-end scenarios. Each lists inputs, expected steps, and
applicable quality gates. The scenarios exercise all universal gates U1-U6
and the domain gates G1, G2, G3, G4, plus all verdict categories, and cover
both the LLM harness flow and the deterministic Python toolchain.

---

## Scenario 1: Standard analysis (object in scope)
- **Input:** a typical Digital Copyright Enforcement and DMCA Takedown
  Automation case with complete inputs (owned asset, infringing URL,
  ownership evidence, US jurisdiction).
- **Expected:** sub-gather-requirements -> sub-evidence-collector ->
  sub-core-analysis -> sub-knowledge-updater -> sub-advisor -> quality gate.
- **Toolchain:** `infringement_detector` (confidence >= 85%),
  `jurisdiction_classifier` (DMCA), `dmca_notice_generator` (all G1
  elements present), `evidence_collector` (chain of custody verified).
- **Gates:** U1-U6 + G1, G2, G3, G4.
- **Verdict target:** Takedown Ready.

## Scenario 2: Minimal-input analysis (defaults)
- **Input:** terse request with minimal data.
- **Expected:** defaults applied with explicit assumption statement; never
  fabricate missing values. Sub-gather-requirements emits at most 2
  clarifying questions or declares defaults with LIMITATION flags
  (degradation Level 3).
- **Gates:** U4, U5, U6.

## Scenario 3: Comparison scenario
- **Input:** compare two objects/cases within the domain (e.g., two
  suspected copies across two jurisdictions).
- **Expected:** side-by-side scorecard + evidence-based winner;
  sub-core-analysis applied to both; `jurisdiction_classifier` resolves each
  URL independently.
- **Gates:** U3 (evidence hierarchy), U6, G1, G2, G3.

## Scenario 4: Risk / feasibility or conflict scenario
- **Input:** assess risk of a borderline case, or resolve conflicting
  signals/actions (e.g., EU Art. 17 upload-filter vs US 512, or .com hosted
  in the EU).
- **Expected:** multi-scenario (best/base/worst) risk output with stated
  precedence where conflicts exist. Verdict leans Partial (some
  jurisdictions) or Inconclusive.
- **Gates:** U2 (disclosure), G1, G2, G3, G4.

## Scenario 5: Degraded-mode scenario
- **Input:** primary sources unreachable OR a required input variable
  missing/stale.
- **Expected:** fallback chain + LIMITATION notice (degradation Level 2-3);
  no fabricated values; verdict maps to Inconclusive when the missing input
  is decisive. `evidence_collector` operates in metadata-only mode with a
  limitation flag; chain-of-custody still seals the record.
- **Gates:** U2, graceful-degradation levels, G1, G2, G3, G4.

## Scenario 6: Deterministic toolchain pipeline (offline)
- **Input:** a JSON case spec referencing an owned asset, a suspect copy,
  infringing URLs, and notice fields.
- **Expected:** `python tools/dmca_cli.py pipeline spec.json` runs
  detect -> classify -> notice -> capture end-to-end offline; notice passes
  G1; evidence case seals and verifies under G4; output JSON is
  deterministic.
- **Gates:** G1, G2, G3, G4; U3 (Tier labels), U5 (template), U6.

### Gate coverage matrix

| Gate | S1 | S2 | S3 | S4 | S5 | S6 |
|------|----|----|----|----|----|----|
| G1 | Y | Y | Y | Y | Y | Y |
| G2 | Y | Y | Y | Y | Y | Y |
| G3 | Y | Y | Y | Y | Y | Y |
| G4 | Y | Y | Y | Y | Y | Y |
| U1-U6 | Y | Y | Y | Y | Y | Y |

### Verdict coverage
Takedown Ready, Partial (some jurisdictions), Insufficient Evidence,
Inconclusive.

### Toolchain coverage
infringement_detector, jurisdiction_classifier, dmca_notice_generator,
evidence_collector, dmca_cli pipeline - all exercised via Scenarios 1, 3, 5,
and 6.
