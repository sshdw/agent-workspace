# SLO and capacity

Status **Proposed** · Owner **Operations contract owner** · Revision **1** · 2026-11-28  
Requirements [Concept §§43–44](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-001, DEC-007](../../DECISION-LOG.md), [threat-model limits](../05-reliability-security/THREAT-MODEL.md), [storage retention](../05-reliability-security/STORAGE-RETENTION.md)

## Scope

Planning targets for the v1 Team Hub serving a small engineering team (on the order of tens of concurrent principals, hundreds of tasks, and single-digit active SSE subscribers per workspace). All numeric SLOs remain **`UNVERIFIED`** until TASK-11 load tests record measurements on the declared topology.

## Service level objectives (initial)

| Objective | Target (planning) | Measurement window | Notes |
| --- | --- | --- | --- |
| API availability | 99.5% monthly | Excluding planned maintenance with notice | Readiness must fail when DB unavailable |
| API latency (p95) | ≤ 500 ms for authenticated CRUD excluding uploads | 5-minute rollups | Stricter per-route limits in threat model |
| Event delivery lag (p95) | ≤ 2 s from commit to subscribed client | Per workspace stream | Backpressure must not drop authorized events silently |
| Scheduler decision | ≤ 1 s after eligible input refresh | Per scheduling tick | Deferrals when quota stale per spec |
| Backup recoverability | New sealed generation ≤ 12 h; alert if > 18 h | Per deployment | [BACKUP-RESTORE.md](../05-reliability-security/BACKUP-RESTORE.md) |
| RPO / RTO | 24 h / 4 h planning | Per drill | Verified only after timed restore |

Error budgets consume on sustained SLO breach; release promotion pauses when budget exhausted until owner disposition.

## Capacity assumptions

| Resource | Baseline assumption | Scale trigger |
| --- | --- | --- |
| Hub CPU | 4 vCPU sustained for mixed API + outbox | p95 latency SLO breach under nominal load |
| Hub memory | 8 GiB working set | OOM or GC pressure in load test |
| PostgreSQL | 4 vCPU, 16 GiB RAM, SSD | Connection pool saturation, replication lag N/A v1 |
| CAS disk | Growth = retained artifact bytes + staging | 80% fullness alert; GC per retention policy |
| Connections | Pool ≤ 32 Hub→DB; client limits per threat model | Tune after TASK-11 |

Concurrent artifact uploads default to per-workspace caps from storage retention. SSE fan-out per workspace capped at 32 streams (threat model); global fairness required under abuse.

## Load and abuse test plan

TASK-11 and Stage 11 execute:

1. Nominal mixed workload: claims, checkpoints, inbox, search, modest artifact traffic.
2. Saturated SSE consumers with slow readers (backpressure).
3. Noisy neighbor across two workspaces (tenant fairness).
4. Auth failure and rate-limit storms (no unbounded lockout).
5. Backup barrier under active writers.

Record command, seed, versions, duration, percentiles, and resource graphs. Fail closed on silent corruption, ACL bypass, or unbounded retry loops.

## Degradation policy

When overloaded, prefer **throttle with `Retry-After`** over shedding authorized durable writes. Pause schedulers and external dispatch before dropping committed outbox delivery. Usage surfaces show stale or unknown quota rather than inventing capacity. Document operator toggles in [RUNBOOKS.md](RUNBOOKS.md).

Cross-links: [observability](OBSERVABILITY.md), [deployment](DEPLOYMENT.md), [test strategy](../07-engineering/TEST-STRATEGY.md).