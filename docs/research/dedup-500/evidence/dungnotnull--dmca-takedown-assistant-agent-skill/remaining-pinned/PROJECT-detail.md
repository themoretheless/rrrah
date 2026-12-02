# PROJECT-detail.md — Skill 172: dmca-takedown-assistant

## Executive Summary

`dmca-takedown-assistant` is a professional-grade harness for Claude Code targeting the
**Digital Copyright Enforcement & DMCA Takedown Automation** domain. It transforms Claude into a domain-expert that delivers
structured, evidence-backed outputs by combining real-time data aggregation,
recognized domain methods, and academic research into a single orchestrated
workflow ending in a risk/limitation-disclosed recommendation.

---

## Problem Statement

Practitioners in this domain face three structural gaps:
1. **Data fragmentation**: authoritative data scattered across sources.
2. **Methodology gaps**: most advice lacks systematic, evidence-graded methods.
3. **No self-improvement**: static tools don't learn from new research.

This skill addresses all three via real-time aggregation, professional
frameworks, and a continuously-updated knowledge crawl pipeline.

---

## Target Users & Use Cases

| User | Trigger Example | Skill Response |
|------|----------------|----------------|
| Practitioner | "Analyze Digital Copyright Enforcement & DMCA Takedown Automation case X" | Full evidenced report |
| Researcher | "What methods apply to Y?" | Method-grounded guidance with citations |
| Decision-maker | "Assess risk/feasibility of Z" | Risk-disclosed assessment with scenarios |
| Learner | "Explain method M in this domain" | Educational framing with evidence |

---

## Harness Architecture

```
USER INPUT
    │
    ▼
[main.md — dmca-takedown-assistant]
    │
    ├─► sub-gather-requirements.md  → Clarify the object of analysis, constraints, timeframe, available inputs, target audience, and language before any data fetching.
    ├─► sub-evidence-collector.md  → Fetch authoritative real-time and reference data for the object: current status/parameters, authoritative documents/standards, and recent developments from domain and academic sources.
    ├─► sub-core-analysis.md  → Detect cross-border copyright infringement of images/video/IP assets on infringing sites and prepare/send jurisdiction-correct takedown requests per legal procedure, with evidence chain.
    ├─► sub-knowledge-updater.md  → Query SECOND-KNOWLEDGE-BRAIN.md for authoritative academic and professional evidence; surface citations with tier labels and flag gaps for the crawl pipeline.
    ├─► sub-advisor.md  → Synthesize all prior analysis into a risk-disclosed conclusion with a full evidence chain and recommended actions.

    └─► [QUALITY GATE — main.md]
            ✓ Claims cited to sources
            ✓ Disclosure included
            ✓ Evidence hierarchy respected
            ✓ Output formatted per template
```

---

## Full Sub-Skill Catalog

### 1. `sub-gather-requirements.md`
- **Purpose:** Clarify the object of analysis, constraints, timeframe, available inputs, target audience, and language before any data fetching.
- **Role:** intake specialist for a Digital Copyright Enforcement & DMCA Takedown Automation engagement
- **Inputs:** Raw user message + any provided materials/inputs.
- **Outputs:** Structured requirements: {object, scope, timeframe, available_inputs, target_audience, language, analysis_type}.
- **Tools:** - Conversation only (no external tools)
- **Quality Gate:** At least one object of analysis confirmed before proceeding.

### 2. `sub-evidence-collector.md`
- **Purpose:** Fetch authoritative real-time and reference data for the object: current status/parameters, authoritative documents/standards, and recent developments from domain and academic sources.
- **Role:** Digital Copyright Enforcement & DMCA Takedown Automation data librarian
- **Inputs:** Requirements object from Step 1.
- **Outputs:** Evidence bundle: {current_data, authoritative_docs, recent_news, reference_benchmarks} with source + date per item.
- **Tools:** - WebSearch, WebFetch (domain + academic sources)
- Read (SECOND-KNOWLEDGE-BRAIN.md for cached benchmarks)
- **Quality Gate:** At least current data + 1 authoritative document retrieved, or a limitation flag if unavailable.

### 3. `sub-core-analysis.md`
- **Purpose:** Detect cross-border copyright infringement of images/video/IP assets on infringing sites and prepare/send jurisdiction-correct takedown requests per legal procedure, with evidence chain.
- **Role:** digital-copyright enforcement & DMCA takedown specialist
- **Inputs:** Copyrighted asset + ownership, suspected infringing URLs, jurisdiction, language.
- **Outputs:** Infringement report + jurisdiction-correct takedown notice(s) + delivery record + counter-notice process + scenarios.
- **Tools:** - Read (SECOND-KNOWLEDGE-BRAIN.md)
- WebSearch, WebFetch (WIPO, US Copyright Office, Lumen, platform agents)
- Perceptual hashing reasoning
- **Quality Gate:** Takedown notice contains all legally required elements; jurisdiction/procedure correctly identified; evidence chain recorded.

### 4. `sub-knowledge-updater.md`
- **Purpose:** Query SECOND-KNOWLEDGE-BRAIN.md for authoritative academic and professional evidence; surface citations with tier labels and flag gaps for the crawl pipeline.
- **Role:** research librarian for Digital Copyright Enforcement & DMCA Takedown Automation
- **Inputs:** Topic keywords from the current analysis.
- **Outputs:** 3-5 knowledge-base citations with Tier labels + flagged gaps.
- **Tools:** - Read (SECOND-KNOWLEDGE-BRAIN.md)
- WebSearch (gap-fill, max 2 queries)
- **Quality Gate:** At least 1 academic/authoritative source surfaced; coverage rating provided.

### 5. `sub-advisor.md`
- **Purpose:** Synthesize all prior analysis into a risk-disclosed conclusion with a full evidence chain and recommended actions.
- **Role:** senior Digital Copyright Enforcement & DMCA Takedown Automation advisor
- **Inputs:** Core analysis scorecard + evidence bundle + knowledge-base evidence.
- **Outputs:** Conclusion (one of N declared categories) + scenarios + key risks + evidence chain + remediation + mandatory disclosure.
- **Tools:** - Reasoning / synthesis
- Skill('sub-knowledge-updater') optional
- **Quality Gate:** Conclusion is exactly one of: Takedown Ready / Partial (some jurisdictions) / Insufficient Evidence / Inconclusive; disclosure appears before the conclusion.


---

## Skill File Format Specification

```markdown
---
name: {skill-name}
description: {one-line summary}
---
## Role & Persona
## Workflow (Harness Flow)
## Sub-skills Available   (main.md only)
## Tools
## Output Format
## Quality Gates
```

---

## E2E Execution Flow

```
1. User invokes /dmca-takedown-assistant [query]
2. main.md → sub-gather-requirements → structured requirements
3. sub-evidence-collector → data bundle
4. core analysis sub-skills → scorecard / signal set
5. sub-knowledge-updater → academic evidence entries
6. sub-advisor/synthesizer → final draft
7. main.md Quality Gate → verify, auto-fix, deliver
```

**Error handling:** primary sources fail → fallback chain → knowledge base →
explicit limitation flag; never silently proceed with stale data.

---

## SECOND-KNOWLEDGE-BRAIN Integration

- **Sources crawled:** academic databases + domain RSS + standards docs
- **Crawl config:** `KNOWLEDGE_CONFIG` in `tools/knowledge_updater.py`
- **Dedup:** SHA256 of DOI/URL
- **Scoring:** recency + keyword relevance + citation count

---

## Quality Gates Definition

Universal gates U1–U6 (see library SKILL-STANDARD.md) plus the domain gates
defined in `skills/main.md`: G1, G2, G3, G4

---

## Test Scenarios

See `tests/test-scenarios.md` for 5+ concrete scenario tests.

---

## Key Design Decisions

1. Domain sub-skills kept separate (distinct methods/data).
2. Authoritative domain sources as primary; global fallback secondary.
3. Disclosure enforced at the quality-gate level, not optional.
4. SECOND-KNOWLEDGE-BRAIN as living memory updated by crawl pipeline.
5. Graceful degradation to knowledge base with explicit limitation flags.

---



---

## Python Toolchain (deterministic, offline-capable)

The harness delegates court-defensible enforcement work to a Python toolchain
so results are reproducible and tamper-evident. Live web gathering stays with
the LLM harness (WebSearch/WebFetch) so it can reason over current sources.

| Module | Purpose |
|--------|---------|
| `config/dmca_config.py` | Central declarative config: 10 jurisdictions, 11 platform designated agents, 6 notice elements, detection thresholds, crawl targets. |
| `tools/infringement_detector.py` | pHash (DCT), dHash, aHash + SHA-256 detection; Hamming-distance confidence scoring; video keyframe matching. |
| `tools/jurisdiction_classifier.py` | ccTLD / WHOIS / Berne-default jurisdiction resolution (US, EU, UK, DE, FR, JP, VN, BR, CA, AU). |
| `tools/dmca_notice_generator.py` | Jurisdiction-correct takedown notice generation with 17 USC 512(c)(3)(A) element enforcement (gate G1). |
| `tools/evidence_collector.py` | Fetch + archive with HMAC-SHA256 per-record + cumulative chain-of-custody sealing (gate G4). |
| `tools/dmca_cli.py` | Unified CLI: detect, classify, notice, capture, verify, pipeline. |
| `tools/knowledge_updater.py` | Weekly academic + daily news crawl pipeline (ArXiv cs.CR/CY/MM/IR + RSS feeds). |
| `tools/validate_project.py` | 8-File Contract + toolchain validator. |
| `tools/run_test_scenarios.py --all` | Full structural + content + unit-suite validator. |

### Verdict Decision Rule
1. **Takedown Ready** - confidence >= 85%, ownership proven, all G1 elements present, jurisdiction resolved, evidence sealed.
2. **Partial (some jurisdictions)** - valid in some jurisdictions, blocked/unclear in others.
3. **Insufficient Evidence** - confidence < 85%, ownership weak, method undocumented, or G1 elements missing. Do NOT send.
4. **Inconclusive** - jurisdiction unresolved (Berne default) and/or degradation Level 2-4. Request more data.

When degradation Level >= 2 or a domain gate fails after 2 retries, the verdict
is capped at Insufficient Evidence / Inconclusive - never Takedown Ready.

## Idea (Vietnamese)

> Tạo skill tự động hóa quy trình phát hiện và báo cáo vi phạm bản quyền hình ảnh, video và tài sản trí tuệ trên các nền tảng xuyên biên giới (DMCA Takedown Assistant), liên tục quét các trang web lậu và tự động soạn thảo, gửi thư yêu cầu gỡ bỏ theo đúng quy trình pháp lý của từng quốc gia.
