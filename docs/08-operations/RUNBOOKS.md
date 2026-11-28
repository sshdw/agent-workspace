# Runbooks

Status **Proposed** · Owner **Operations contract owner** · Revision **1** · 2026-11-28  
Requirements [Concept §§24, 43](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-001, DEC-007](../../DECISION-LOG.md), [deployment](DEPLOYMENT.md), [backup and restore](../05-reliability-security/BACKUP-RESTORE.md), [recovery](../05-reliability-security/RECOVERY-SPEC.md)

Operator procedures assume authorized root or deployment role, audited actions, and coordination with the product owner for production cutover.

## Hub will not start or readiness fails

1. Check process logs for configuration validation errors and migration failures.
2. Verify database reachability from Hub host with migration credentials (read-only check first).
3. Confirm schema version matches deployed Hub binary manifest.
4. Verify CAS root mount present, permissions correct, and free space above alert threshold.
5. If migration partially applied, stop Hub, restore database from last recoverable generation or roll forward only with owner approval.
6. After fix, confirm `getReadiness` before re-enabling schedulers.

## Database connection exhaustion

1. Identify connection pool saturation vs. PostgreSQL `max_connections`.
2. Terminate orphaned application sessions from prior deployment incarnations.
3. Inspect long-running queries blocking outbox dispatch.
4. Temporarily reduce concurrent background jobs per [SLO-CAPACITY.md](SLO-CAPACITY.md).
5. Scale vertically or tune pool only after identifying leak or missing release.

## SSE / event stream storm

1. Confirm per-principal and per-workspace stream caps enforced ([THREAT-MODEL.md](../05-reliability-security/THREAT-MODEL.md)).
2. Identify slow consumers; disconnect unauthorized or stale sessions.
3. Measure outbox lag; pause non-critical dispatch if lag exceeds SLO.
4. Verify cursor invalidation after permission revocation (E2E-16 pattern).
5. Document affected workspaces and replay boundary.

## Lease and claim storm

1. Inspect expired leases not yet processed; run scheduled expiration job if healthy.
2. Check for clock skew between Hub and database.
3. Verify fencing rejects stale worker writes in logs.
4. If mass participant disconnect, enable recovery jobs and monitor DLQ depth.
5. Communicate expected reclaim delays to workspace owners.

## Backup failure or stale generation

1. Review backup job logs and barrier abort reasons.
2. Verify backup identity credentials and repository reachability.
3. Confirm no active barrier deadlock; release only with owner approval.
4. If generation older than 18 hours, page operator per [BACKUP-RESTORE.md](../05-reliability-security/BACKUP-RESTORE.md).
5. Do not mark deployment production-ready until a successful seal and inventory.

## Restore rehearsal (non-production)

Follow [BACKUP-RESTORE.md](../05-reliability-security/BACKUP-RESTORE.md) in an isolated environment:

1. Disable external integrations and schedulers.
2. Restore database and CAS from selected manifest.
3. Create fresh deployment incarnation; invalidate old sessions and leases.
4. Run abbreviated E2E subset on restored data.
5. Record RPO/RTO measurements and unresolved external effects.

## Rollback {#rollback}

1. Halt Hub traffic at ingress.
2. Deploy prior known-good binary and SPA manifest.
3. If schema migrated forward, prefer **forward fix**; database downgrades require restore, not in-place rollback.
4. Rotate credentials if rollback follows suspected compromise.
5. Re-run readiness and smoke checks before traffic restore.

## Quota observation degraded

1. Identify provider adapters reporting `unknown` or stale freshness ([USAGE-QUOTA-SPEC.md](../04-integrations/USAGE-QUOTA-SPEC.md)).
2. Scheduler must defer rather than assume capacity when required windows missing (**OQ-007** remains open until live evidence).
3. Do not route subscription OAuth through Hub to “fix” telemetry.
4. Record adapter version, mode, and owner-visible limitation in incident notes.

## Scheduled maintenance

1. Announce window; pause schedulers and external dispatch.
2. Drain in-flight commits; verify outbox lag near zero.
3. Apply upgrades or migrations; run readiness.
4. Re-enable integrations in order: database → events → schedulers → external connectors.
5. Post-maintenance: verify backup success within next scheduled cycle.