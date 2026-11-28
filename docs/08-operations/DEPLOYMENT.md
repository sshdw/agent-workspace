# Deployment

Status **Proposed** · Owner **Operations contract owner** · Revision **1** · 2026-11-28  
Requirements [Concept §§41–43](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-001, DEC-006–008, DEC-010](../../DECISION-LOG.md), [technology baseline](../02-architecture/TECH-STACK.md), [threat model](../05-reliability-security/THREAT-MODEL.md)

## Purpose and scope

Define the approved v1 **Team Hub** topology: one authoritative PostgreSQL database, one content-addressed artifact root, one Hub process bundle, operator-managed ingress, and participant-local CLI, MCP, and optional Runner. This document is the canonical deployment contract for Stage 0. Measured install evidence on the declared targets remains `NOT_RUN` until TASK-01 and TASK-11 record it.

## Target topology

| Component | Placement | Notes |
| --- | --- | --- |
| Hub API + SSE + HTTP MCP | Single Linux VPS or equivalent self-hosted host | Rust binary; binds loopback or private interface behind ingress |
| PostgreSQL **18.7** | Co-located or managed instance on private network | Same major as [Stage 0 CI evidence](../02-architecture/TECH-STACK.md#postgresql-and-deployment-evidence); not exposed publicly |
| Artifact store (CAS) | Local filesystem on Hub host | Dedicated mount; separate from database files; backup identity has read-only enumeration |
| Web SPA static assets | Served from same origin as API | Same exact origin at trusted ingress per [threat model](../05-reliability-security/THREAT-MODEL.md); [DEC-010](../../DECISION-LOG.md) selects transports, not host layout |
| CLI / stdio MCP / Runner | Participant workstations | Outbound TLS to Hub; provider secrets remain local |

Initial connectivity assumes **Tailscale** or equivalent private overlay (DEC-001). Public Internet exposure requires documented TLS, trusted ingress headers, and firewall rules from [THREAT-MODEL.md](../05-reliability-security/THREAT-MODEL.md).

## Environment separation

Maintain at least **development**, **staging**, and **production** with distinct databases, CAS roots, deployment secrets, and workspace data. Never point a development build at production credentials. Synthetic fixtures only in non-production. Configuration is environment-scoped; promotion uses immutable versioned artifacts and recorded schema/application versions per [RELEASE-CHECKLIST.md](RELEASE-CHECKLIST.md).

## Install and upgrade sequence

1. Provision host, filesystem, and network per threat-model ingress rules.
2. Install pinned PostgreSQL; create dedicated roles (application, migration, backup-only).
3. Create empty CAS root with restrictive ownership; verify no symlink escape from staging paths.
4. Deploy Hub binary and SPA bundle at a pinned version; supply secrets via environment or secret store, not the repository.
5. Run migrations once from the migration identity; fail closed on partial application.
6. Verify `getLiveness` and `getReadiness` before enabling schedulers and external integrations.
7. Record deployment manifest: image/binary digest, schema version, configuration hash (non-secret), and operator approval reference.

Upgrade rolls forward through the same migration path. Rollback requires a known-good prior manifest and the procedure in [RUNBOOKS.md](RUNBOOKS.md#rollback). Database downgrade is unsupported without restore from backup.

## Secrets and configuration

- Hub session signing, database URLs, backup encryption keys, and connector credentials live outside Git.
- Subscription OAuth and vendor API keys for quota probes stay on participant machines per architectural invariants.
- Rotate deployment credentials after compromise, restore, or major personnel change per [INCIDENT-RESPONSE.md](INCIDENT-RESPONSE.md).
- Validate configuration at startup; reject unknown critical keys and unsafe TLS modes.

## TLS and ingress

Remote access uses HTTPS end-to-end. Terminate TLS at a reviewed reverse proxy or the Hub listener with operator-approved cipher suites. Accept `Forwarded`/`X-Forwarded-*` only from configured trusted hops. Align cookie `Secure`, CSRF, and CORS policy with the single approved SPA origin. Certificate rotation and trust-store updates are deployment verification gates (`NOT_RUN` at Stage 0).

## Capacity and scaling posture

v1 assumes a **single active Hub writer** per deployment with horizontal scale-out deferred. Scale vertically first; document CPU, memory, connection pool, and disk thresholds in [SLO-CAPACITY.md](SLO-CAPACITY.md). Read replicas and multi-Hub active/active are out of scope unless approved by ADR.

## Verification gates

| Gate | Stage 0 state | Product owner |
| --- | --- | --- |
| Clean install on declared Linux target | `NOT_RUN` | TASK-01, TASK-11 |
| TLS and ingress hardening | `NOT_RUN` | TASK-11 |
| Tailscale/private access pattern | Documented | Owner network policy |
| Immutable artifact promotion | Contract only | TASK-12 |

Cross-links: [backup and restore](../05-reliability-security/BACKUP-RESTORE.md), [observability](OBSERVABILITY.md), [database schema](../03-contracts/DATABASE-SCHEMA.md).