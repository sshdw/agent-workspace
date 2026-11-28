# TASK-11-PRODUCTION-VALIDATION — Staging production parity, load and restore drills

Status **Draft** · Owner **Participant 1 (operations lead)** · Revision **1** · 2026-11-28  
Stage **11** · [Registry](../TASK-REGISTRY.md) · [Test strategy](../TEST-STRATEGY.md) · [Acceptance matrix](../ACCEPTANCE-CRITERIA.md)

- **Requirements** — REQ-09, REQ-11, REQ-16 · [Concept §§43–44](../../../AGENT-WORKSPACE-CONCEPT.md) · DEC-001/007/008 · E2E-20
- **Dependencies** — [TASK-10-INTEGRATION](TASK-10-INTEGRATION.md); [deployment](../../08-operations/DEPLOYMENT.md), [SLO-CAPACITY](../../08-operations/SLO-CAPACITY.md), [backup/restore](../../05-reliability-security/BACKUP-RESTORE.md), [threat model](../../05-reliability-security/THREAT-MODEL.md), [observability](../../08-operations/OBSERVABILITY.md).
- **Objective** — Measure production-like deployment behavior: security negatives, load/soak, backup/restore timing, and observability alerts on an isolated environment.
- **Scope** — Staging topology per DEPLOYMENT; timed backup/restore drill; SLO verification; threat-model scenario table execution; RPO/RTO recording; penetration-style negative tests for ACL/XSS/SSRF/rate limits.
- **Non-goals** — Using production customer data; claiming RPO/RTO without measured drill; skipping drill because staging differs silently.
- **Target files** — `deploy/staging/**`, `tests/load/**`, `tests/security/**`, `crates/hub/tests/production_gates.rs`, `.github/workflows/production-validation.yml` (manual/scheduled), evidence markdown under `docs/08-operations/evidence/` (redacted).
- **Inputs / outputs** — Load profiles, drill manifests, alert snapshots, measured percentiles, owner sign-off packet for TASK-12.
- **References** — PostgreSQL backup barrier semantics from [BACKUP-RESTORE.md](../../05-reliability-security/BACKUP-RESTORE.md); initial rate limits from [THREAT-MODEL.md](../../05-reliability-security/THREAT-MODEL.md).
- **Implementation plan** — Provision staging; automate deploy; run load suite; execute restore into clean env; run security test pack; file gaps as defects with severity.
- **Edge cases** — Restore with unknown external effects, partial artifact loss, concurrent backup barrier failure, stream saturation, cross-tenant probe attempts.
- **Tests** — Scripted load/security commands recorded in TEST-STRATEGY; `NOT_RUN` in Stage 0. E2E-20 validates backup/restore user-visible behavior after drill.
- **Acceptance** — Measured RPO/RTO within approved planning bounds or explicit owner waiver; SLO breaches explained with remediation; critical security rows in threat model exercised with PASS or documented FAIL remediated.
- **Review** — Independent security review on negative test results; operations review on runbook accuracy post-drill.
- **Evidence** — All `UNVERIFIED` at Stage 0; TASK-11 closes TBD-03/TBD-14 evidence gaps when run.
- **Open questions** — Exact load tools require owner approval before gate (TEST-STRATEGY Stage 11).