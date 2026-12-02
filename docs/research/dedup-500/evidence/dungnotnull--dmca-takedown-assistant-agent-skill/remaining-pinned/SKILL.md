---
name: dmca-takedown-assistant
description: Copyright Infringement Detection and DMCA Takedown Assistant Across Border Platforms. Use this skill for: copyright infringement analysis, DMCA takedown notice generation, jurisdiction classification, evidence collection, cross-border enforcement, perceptual hash detection, and digital copyright enforcement workflows. ALWAYS use this skill when user mentions: DMCA, copyright infringement, takedown notice, pirated content, content removal, copyright enforcement, cease and desist, IP protection, platform DMCA agent, or jurisdiction-specific takedown procedures.
version: 1.1.0
author: dmca-takedown-assistant development team
compatibility: Claude Code 1.0+, Python 3.11+
---

# DMCA Takedown Assistant - Skill Registry Documentation

## Overview

The DMCA Takedown Assistant is a production-grade, evidence-backed analytical system for digital copyright enforcement. This document serves as the comprehensive skill registry, detailing the flexible agent & skill architecture, execution protocols, and integration patterns.

### System Architecture

```
┌─────────────────────────────────────────────────────────────────┐
│                    SKILL REGISTRY                                │
│  ┌───────────────────────────────────────────────────────────┐ │
│  │  Skill Descriptor Database                                │ │
│  │  - Input/Output Schemas                                  │ │
│  │  - Dependencies & Priorities                             │ │
│  │  - Execution Metadata                                    │ │
│  └───────────────────────────────────────────────────────────┘ │
│                                                                │
│  ┌─────────────┐  ┌──────────────┐  ┌────────────────────┐   │
│  │   Skill     │  │   Hooks      │  │   Executors        │   │
│  │ Discovery   │  │ Chain        │  │                    │   │
│  └─────────────┘  └──────────────┘  └────────────────────┘   │
└─────────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────────┐
│                    EXECUTION ENGINE                               │
│  ┌───────────────────────────────────────────────────────────┐ │
│  │  Lifecycle Management                                      │ │
│  │  1. Pre-validation Hooks                                  │ │
│  │  2. Input Schema Validation                               │ │
│  │  3. Dependency Resolution                                │ │
│  │  4. Executor Invocation                                   │ │
│  │  5. Output Schema Validation                              │ │
│  │  6. Post-execution Hooks                                  │ │
│  └───────────────────────────────────────────────────────────┘ │
└─────────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────────┐
│                 PYTHON TOOLCHAIN                                 │
│  infringement_detector │ jurisdiction_classifier │             │
│  dmca_notice_generator │ evidence_collector      │ dmca_cli    │
└─────────────────────────────────────────────────────────────────┘
```

## Registered Skills

### Core Analysis Skills

| Skill ID | Name | Priority | Dependencies | Description |
|----------|------|----------|--------------|-------------|
| `gather-requirements` | Requirements Intake Specialist | CRITICAL | None | Clarifies analysis object, constraints, timeframe, inputs, audience, language |
| `evidence-collector` | Digital Copyright Data Librarian | HIGH | gather-requirements | Fetches authoritative real-time and reference data from domain sources |
| `core-analysis` | Digital Copyright Enforcement Specialist | CRITICAL | gather-requirements, evidence-collector | Detects infringement, classifies jurisdiction, generates notices, captures evidence |
| `knowledge-updater` | Research Librarian | NORMAL | None | Queries knowledge base, surfaces academic evidence, flags gaps |
| `advisor` | Senior Copyright Enforcement Advisor | CRITICAL | core-analysis, knowledge-updater | Synthesizes risk-disclosed conclusions with evidence chains |

### Skill Descriptors

#### gather-requirements

```yaml
skill_id: gather-requirements
name: Requirements Intake Specialist
description: Clarifies the object of analysis, constraints, timeframe, available inputs, target audience, and language before any data fetching.
version: 1.0.0
priority: CRITICAL
input_schema:
  type: object
  properties:
    raw_user_message:
      type: string
      description: The user's initial request or query
    provided_materials:
      type: array
      items:
        type: string
      description: Optional file paths or URLs provided by user
    language:
      type: string
      enum: [en, vi]
      description: Preferred output language
  required: [raw_user_message]
output_schema:
  type: object
  properties:
    object_of_analysis:
      type: string
      description: The specific asset, URL, or case being analyzed
    scope:
      type: string
      description: Analysis scope and boundaries
    timeframe:
      type: string
      description: Applicable timeframe for analysis
    available_inputs:
      type: array
      items:
        type: string
      description: Available input materials
    target_audience:
      type: string
      description: Intended audience for report
    language:
      type: string
      description: Confirmed output language
    analysis_type:
      type: string
      enum: [infringement_detection, notice_generation, evidence_collection, jurisdiction_classification, full_analysis]
      description: Type of analysis to perform
  required: [object_of_analysis, language, analysis_type]
dependencies: []
tags: [intake, validation, language_detection]
requires_tools: []
produces_artifacts: [requirements.json]
```

#### evidence-collector

```yaml
skill_id: evidence-collector
name: Digital Copyright Data Librarian
description: Fetches authoritative real-time and reference data for the object, including current status, authoritative documents, and recent developments.
version: 1.0.0
priority: HIGH
input_schema:
  type: object
  properties:
    requirements:
      type: object
      description: Output from gather-requirements
    sources:
      type: array
      items:
        type: string
      description: Specific sources to query (optional)
  required: [requirements]
output_schema:
  type: object
  properties:
    current_data:
      type: object
      description: Current status and parameters
    authoritative_docs:
      type: array
      items:
        type: object
      description: Authoritative documents and standards
    recent_news:
      type: array
      items:
        type: object
      description: Recent developments from domain sources
    degradation_level:
      type: integer
      minimum: 0
      maximum: 4
      description: Data availability degradation level
  required: [current_data, authoritative_docs, degradation_level]
dependencies: [gather-requirements]
tags: [data_collection, real_time, authoritative]
requires_tools: [WebSearch, WebFetch, Read]
produces_artifacts: [evidence_bundle.json]
```

#### core-analysis

```yaml
skill_id: core-analysis
name: Digital Copyright Enforcement Specialist
description: Detects cross-border copyright infringement, classifies jurisdiction, generates jurisdiction-correct takedown notices, and captures tamper-evident evidence.
version: 1.0.0
priority: CRITICAL
input_schema:
  type: object
  properties:
    copyrighted_asset:
      type: string
      description: Path or URL to copyrighted asset
    ownership_proof:
      type: object
      description: Documentation of ownership
    infringing_urls:
      type: array
      items:
        type: string
      description: URLs suspected of infringement
    jurisdiction:
      type: string
      description: Target jurisdiction (optional, auto-detected)
    language:
      type: string
      description: Output language
  required: [copyrighted_asset, ownership_proof, infringing_urls]
output_schema:
  type: object
  properties:
    infringement_report:
      type: object
      description: Detailed infringement detection results
    notice:
      type: object
      description: Jurisdiction-correct takedown notice
    evidence_record:
      type: object
      description: Tamper-evident evidence chain
    counter_notice_process:
      type: object
      description: Counter-notice procedure and timeline
    verdict:
      type: string
      enum: [Takedown Ready, Partial (some jurisdictions), Insufficient Evidence, Inconclusive]
      description: Final verdict category
  required: [infringement_report, notice, evidence_record, verdict]
dependencies: [gather-requirements, evidence-collector]
tags: [enforcement, detection, jurisdiction, notice_generation]
requires_tools: [WebSearch, WebFetch, Read, Bash]
produces_artifacts: [infringement_report.json, takedown_notice.txt, evidence_chain.json]
```

## Input/Output Schemas

### Universal Input Context

All skills receive a universal context object containing:

```typescript
interface ExecutionContext {
  case_id: string;
  language: "en" | "vi";
  start_time: datetime;
  metadata: Record<string, any>;
  state: Map<string, any>;
  evidence_chain: EvidenceEntry[];
  degradation_level: number;
}
```

### Universal Output Envelope

All skills return outputs wrapped in a standard envelope:

```typescript
interface OutputEnvelope {
  success: boolean;
  data: Record<string, any>;
  error?: ErrorInfo;
  metadata: {
    skill_id: string;
    version: string;
    execution_time_ms: number;
    degradation_level: number;
    evidence_references: string[];
  };
}
```

## Execution Lifecycle

### Phase 1: Registration

1. **Skill Declaration**: Skills declare capabilities via `SkillDescriptor`
2. **Schema Registration**: Input/output schemas registered for validation
3. **Dependency Resolution**: Dependency graph validated for cycles
4. **Hook Attachment**: Lifecycle hooks attached to skill chain

### Phase 2: Validation

1. **Pre-validation Hooks**: Custom validation logic
2. **Schema Validation**: Input validated against JSON schema
3. **Dependency Check**: Required skills verified as available
4. **Resource Check**: Required tools and artifacts verified

### Phase 3: Execution

1. **Pre-execution Hooks**: Logging, caching, circuit-breaking
2. **Executor Invocation**: Skill executor runs with inputs
3. **Retry Logic**: Failed executions retry with backoff
4. **Post-execution Hooks**: Evidence capture, metrics collection

### Phase 4: Verification

1. **Output Validation**: Output validated against schema
2. **Evidence Sealing**: Results sealed in evidence chain
3. **Metrics Recording**: Performance metrics updated
4. **State Transition**: Skill state marked SUCCEEDED/FAILED/DEGRADED

## Hooks System

### Available Hooks

| Hook | Purpose | Configuration |
|------|---------|---------------|
| `LoggingHook` | Structured logging of all lifecycle events | log_level, log_format |
| `EvidenceChainHook` | Tamper-evident evidence capture | evidence_dir |
| `DegradationMonitorHook` | Graceful degradation management | thresholds, recovery |
| `CacheHook` | Result caching for expensive operations | ttl_seconds |
| `CircuitBreakerHook` | Circuit breaker for failing services | failure_threshold |
| `TimeoutHook` | Execution timeout enforcement | default_timeout |
| `RateLimitHook` | Rate limiting for API calls | max_calls_per_minute/hour |

### Hook Configuration

```python
from architecture.production_hooks import HookConfig, create_production_hooks

config = HookConfig(
    enable_validation=True,
    enable_metrics=True,
    enable_logging=True,
    enable_cache=True,
    cache_ttl_seconds=3600,
    max_retries=3,
    log_level="INFO",
)

hooks = create_production_hooks(
    config=config,
    evidence_dir=Path("evidence_store"),
)

for hook in hooks:
    registry.add_hook(hook)
```

## Error Handling

### Degradation Levels

| Level | Condition | Behavior |
|-------|-----------|----------|
| 0 | All primary sources reachable | Full evidenced analysis |
| 1 | Some primary sources fail | Use secondary sources, flag substitutions |
| 2 | Most live sources fail | Knowledge base only, flag as historical |
| 3 | Required input missing/stale | Proceed with available, mark unavailable |
| 4 | All sources and KB fail | Emit DATA UNAVAILABLE, do not fabricate |

### Error Recovery

| Error Type | Detection | Recovery | Retry Limit |
|------------|-----------|----------|-------------|
| Source timeout | No response 30s | Retry alternate source | 3 |
| Invalid input | Schema mismatch | Ask user to confirm | 2 |
| Missing input | Field absent | Proceed with flag | N/A |
| Stale data | Timestamp old | Flag, request refresh | 1 |
| Knowledge miss | No matches | WebSearch gap-fill | 2 |

## Python Toolchain Integration

### Tool Delegation Protocol

The harness delegates deterministic, court-defensible work to Python modules:

```python
# From skills/sub-core-analysis.md
python tools/infringement_detector.py detect \
    --query ./copyrighted.png \
    --candidate ./suspect.png

python tools/jurisdiction_classifier.py \
    https://example.co.uk/infringing

python tools/dmca_cli.py notice \
    --spec notice_spec.json

python tools/evidence_collector.py capture \
    --url https://example.com/content \
    --case-id case-123

python tools/dmca_cli.py verify case-123
```

### Tool Response Format

All tools return JSON with standard envelope:

```json
{
  "success": true,
  "data": {...},
  "error": null,
  "metadata": {
    "version": "1.1.0",
    "timestamp": "2026-07-20T10:30:00Z",
    "execution_time_ms": 250,
    "degradation_level": 0
  }
}
```

## Performance Monitoring

### Metrics Collection

Each skill automatically tracks:

- `invocation_count`: Total executions
- `success_count`: Successful executions
- `failure_count`: Failed executions
- `total_duration_ms`: Cumulative execution time
- `avg_duration_ms`: Average execution time
- `success_rate`: Success rate (0.0-1.0)
- `degradation_count`: Degraded-mode executions

### Metrics Query

```python
metrics = registry.get_metrics("core-analysis")
print(f"Success rate: {metrics.success_rate:.1%}")
print(f"Avg duration: {metrics.avg_duration_ms:.0f}ms")
```

## Quality Gates

### Universal Gates (U1-U6)

| Gate | Criterion | Auto-Fix | Enforcement |
|------|-----------|----------|-------------|
| U1 | ≥3 sources cited, ≥1 academic/authoritative | Fetch from KB/evidence collector | Append missing sources |
| U2 | Disclosure before recommendation | Prepend disclosure | Block until present |
| U3 | Evidence hierarchy (Tier 1-4) per source | Annotate tiers | Tag each source |
| U4 | Language matches preference | Translate output | Detect language |
| U5 | Output template compliance | Reformat to template | Check sections |
| U6 | Claims traceable to sources | Flag unsupported | Mark claims |

### Domain Gates (G1-G4)

| Gate | Criterion | Auto-Fix | Enforcement |
|------|-----------|----------|-------------|
| G1 | Notice contains all 17 USC 512 elements | Complete elements | Block send if missing |
| G2 | Jurisdiction correctly identified | Re-classify | Run classifier |
| G3 | Detection method documented | Document method | Record + confidence |
| G4 | Chain of custody recorded | Add delivery process | Verify evidence |

## Extension Points

### Adding a New Skill

1. **Create Skill Descriptor**: Define inputs, outputs, dependencies
2. **Implement Executor**: Extend `SkillExecutor` base class
3. **Register with Registry**: `registry.register(descriptor, executor)`
4. **Attach Hooks**: Add to hook chain if needed
5. **Test**: Verify schema validation and execution

### Custom Hooks

```python
from architecture.skill_registry import SkillHook

class CustomHook(SkillHook):
    def get_name(self) -> str:
        return "custom_hook"

    def pre_execute(self, descriptor, inputs):
        # Custom logic
        return True, None

registry.add_hook(CustomHook())
```

## Deployment Configuration

### Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `DMCA_EVIDENCE_DIR` | `./evidence_store` | Evidence storage directory |
| `DMCA_LOG_LEVEL` | `INFO` | Logging level |
| `DMCA_CACHE_TTL` | `3600` | Cache TTL in seconds |
| `DMCA_TIMEOUT` | `120` | Default timeout in seconds |
| `DMCA_MAX_RETRIES` | `3` | Maximum retry attempts |

### Production Checklist

- [ ] All skills registered with descriptors
- [ ] Input/output schemas validated
- [ ] Hooks configured and attached
- [ ] Evidence directory secured
- [ ] Logging configured
- [ ] Circuit breakers enabled
- [ ] Rate limits configured
- [ ] Monitoring enabled
- [ ] Quality gates enforced
- [ ] Toolchain tested offline

## Troubleshooting

### Skill Not Found

**Cause**: Skill not registered or dependency missing

**Solution**:
```python
# Verify registration
descriptor = registry.get("skill-id")
if not descriptor:
    # Register dependencies first
```

### Validation Failures

**Cause**: Input/output doesn't match schema

**Solution**:
```python
# Check schema
is_valid, error = registry.validate_inputs(descriptor, inputs)
if not is_valid:
    print(f"Validation error: {error}")
```

### Circuit Breaker Open

**Cause**: Too many recent failures

**Solution**:
```python
# Check circuit status
if circuit_breaker.is_open("skill-id"):
    circuit_breaker.reset("skill-id")
```

## Version History

### v1.1.0 (Current)
- Flexible agent & skill architecture
- Production hooks system
- Comprehensive skill registry
- Evidence chain sealing
- Performance monitoring

### v1.0.0
- Initial release with basic harness
- 5 core sub-skills
- Python toolchain integration
- Quality gates U1-U6, G1-G4

---

**Document Version**: 1.1.0
**Last Updated**: 2026-07-20
**Maintained By**: dmca-takedown-assistant development team
