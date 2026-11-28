# Observability

Status **Proposed** · Owner **Operations contract owner** · Revision **1** · 2026-11-28  
Requirements [Concept §§23, 39, 43](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-001, DEC-007](../../DECISION-LOG.md), [privacy and telemetry](../05-reliability-security/PRIVACY-TELEMETRY.md), [threat model](../05-reliability-security/THREAT-MODEL.md)

## Principles

Hub remains deterministic and must not depend on an LLM for operations. Telemetry explains **what the system did**, not what a model guessed. Report unavailable dimensions as `unknown` or `unsupported` rather than simulating them. Never log raw secrets, session proofs, provider subscription tokens, or undigested artifact payloads.

## Signal types

| Signal | Primary consumers | Content boundaries |
| --- | --- | --- |
| Structured application logs | Operators, incident response | Correlation IDs, workspace/project IDs where authorized, operation outcomes, redacted errors |
| Metrics | Capacity planning, SLO alerting | Request rates, latencies, queue depths, pool freshness, backup age, stream counts |
| Audit timeline | Security, compliance, debugging | Authoritative actor, action, target, version; distinct from debug logs |
| Traces (optional) | Performance diagnosis | Spans for HTTP, DB, outbox dispatch, artifact I/O; no PII in span attributes |
| Health endpoints | Orchestration, load balancers | Liveness vs readiness separation per TASK-01 |

## Required dimensions

Attach, where applicable:

- `deployment_incarnation` — fresh after restore or major credential rotation
- `workspace_id`, `project_id` — only when the acting principal is authorized to know them
- `task_attempt_generation`, `lease_generation` — for coordination debugging
- `event_cursor`, `outbox_sequence` — for replay gaps (no cross-tenant aggregation without ACL)
- `provider_observation_freshness` — for Usage surfaces; mark stale sources honestly

## Log levels and retention

- **Error** — failed mutations after validation, backup barriers aborted, unrecoverable corruption signals
- **Warn** — throttling, stale quota, advisory overlap, retry exhaustion approaching DLQ
- **Info** — lifecycle transitions, backup generations sealed, deployment manifest applied
- **Debug** — disabled in production by default; never enables secret payload logging

Align debug log retention with [STORAGE-RETENTION.md](../05-reliability-security/STORAGE-RETENTION.md). Audit retention meets product policy and backup scope. Operator log shipping to third parties requires explicit owner approval and redaction review.

## Metrics catalog (initial)

Proposed counters/gauges/histograms; exact instrumentation is product work (`NOT_RUN`):

| Metric family | Examples | Alerts tie to |
| --- | --- | --- |
| API | `http_requests_total`, `http_request_duration_seconds` | [SLO-CAPACITY.md](SLO-CAPACITY.md) |
| Events | `sse_active_streams`, `outbox_lag_seconds`, `inbox_pending` | E2E-11 behavior |
| Tasks | `claims_active`, `lease_expirations_total`, `recovery_jobs_running` | Runbook lease storms |
| Storage | `artifact_bytes_staged`, `cas_verification_failures` | E2E-24 |
| Usage | `quota_observation_age_seconds`, `scheduler_deferrals_total` | OQ-007 evidence gaps |
| Ops | `backup_last_success_timestamp`, `migration_version` | [BACKUP-RESTORE.md](../05-reliability-security/BACKUP-RESTORE.md) |

## Dashboards and operator views

The Human UI Usage dashboard consumes the same normalized observation contract as the API ([USAGE-QUOTA-SPEC.md](../04-integrations/USAGE-QUOTA-SPEC.md)). Operator dashboards may use separate tooling (for example Prometheus/Grafana) as long as labels respect workspace isolation. Cross-workspace operational views require root-operator role and are out of band for standard members.

## Verification

Stage 0 defines contracts only. TASK-11 must demonstrate redaction tests, representative metric cardinality bounds, and alert routing on a staging deployment. Load-generated observability evidence belongs in production validation, not Stage 0 fixtures.