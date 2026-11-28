# ADR-0002 — PostgreSQL persistence and artifact publication

- Owner Agent Workspace owner
- Status `draft` · revision 1 · 2026-11-27
- Addresses TBD-02 and persistence portions of OQ-003 through OQ-006, TBD-08, TBD-09 and TBD-14
- Requirements [Concept §§3, 12–29, 39–44, 50, 52](../../../AGENT-WORKSPACE-CONCEPT.md), [DEC-007–011](../../../DECISION-LOG.md)
- Evidence and design [Wave 1 stack](../TECH-STACK.md), [Wave 1 reference implementations](../../04-integrations/REFERENCE-IMPLEMENTATIONS.md), [data model](../../03-contracts/DATA-MODEL.md), [database schema](../../03-contracts/DATABASE-SCHEMA.md), [concurrency](../../05-reliability-security/CONCURRENCY-SPEC.md), [retention](../../05-reliability-security/STORAGE-RETENTION.md), [backup and restore](../../05-reliability-security/BACKUP-RESTORE.md)

## Context

DEC-007 approves PostgreSQL for canonical state and durable events and a content-addressed local artifact store behind an adapter. DEC-009 keeps source repositories on participants' machines. DEC-010 requires durable SSE replay. The schema must bind actions to the tenant, current authority and current work generation, and must support consistent replay, recovery and explicit external uncertainty. A database commit cannot by itself prove an external Git action or a successful filesystem write.

## Proposed decision

- Model canonical state as tenant-keyed relational records. Use UUID identities, composite workspace foreign keys, unique open execution ownership and explicit immutable version identity. Authorize operations in the shared domain. Persist a separate attempt and lease with monotonically increasing per-task generation, the exact credential/session and an expiry determined by the Hub. Use the workspace clock first for graph edits, ownership, credential-dependent writes, retention and event-affecting state.
- Treat task pause as a scheduling hold. A retained lease receives a fixed cap at its current deadline. An explicit release ends ownership and starts recovery under the hold. External process controls have capability-gated intent and confirmation independent of the hold. For resource conflicts, block overlapping same-worktree path locks unless audited override applies. Warn for overlap across verified distinct worktrees on the same branch. Detailed resource interpretation follows the approved Git/resource contract.
- Allocate ordered outbox positions transactionally under the workspace clock. Store a stable event UUID, use `LISTEN/NOTIFY` only as a wake-up hint, and recover missed hints by durable polling. Bind an opaque cursor to the authorized view and history epoch. A consistent snapshot reads the authorized projection and its high-water position together. Replay retention advances a contiguous prefix; addressed inbox acknowledgments and outbox positions are independent.
- Persist accepted operation outcomes and retry identity by actor and workspace. Retain compacted idempotency tombstones as specified in the retention contract. Persist external intent before dispatch, use destination idempotency if available and reconcile uncertain outcomes. Use a bounded durable work queue with fenced claims and operator-visible dead letters.
- Store artifact bytes in a tenant-scoped SHA-256 address space. Authorize a bounded staging intent, verify bytes and make them durable before committing the immutable artifact version and its byte pin. Release pins only under retention and backup rules. Coordinate deletion via a durable reservation and a clock-protected move to a uniquely named trash key. Use versioned SQLx migrations, an isolated schema fixture and a restore barrier that invalidates restored authority and replay epochs.

## Alternatives considered

| Option | Disposition |
| --- | --- |
| Database sequence or insertion timestamp as the SSE cursor | A reservation made before an overlapping commit can leave a replay gap if the client advances past it. Allocate positions and commit under the same workspace row lock. |
| Per-aggregate event sequence alone | Adequate for one aggregate. A workspace fan-in and its authorized snapshot would require additional resume bookkeeping, including graph and scope changes across aggregates. |
| Notification-only or a separate event broker | Notifications are wake-up hints. An additional broker introduces an operations and consistency boundary outside DEC-007. |
| Lease based on a process handle, heartbeat or optimistic task revision alone | These cannot prove current ownership across replacement or revoke. Bind every guarded effect to the durable attempt and generation and check expiry and credentials at the write boundary. |
| Commit artifact metadata before upload completion | A crash can advertise an artifact whose bytes were never verified. Publish verified bytes before the metadata transaction and reconcile invisible orphan bytes. |
| Global digest pool across workspaces or a first-release object storage service | Tenant-local keys have a smaller isolation and recovery boundary. The storage adapter can later support object storage after its guarantees are verified separately. |

## Consequences and evidence gates

The workspace clock serializes relatively short state transitions. Large uploads, client I/O, external dispatch and response delivery stay outside locks. Measure contention and snapshot performance at the approved capacity target before changing this boundary. Cross-tenant data paths and irreversible work require separate verification. A physical disk failure can make valid metadata temporarily unavailable. Restoring the database and verified bytes within the approved RPO/RTO remains an operational acceptance requirement.

[The separate Wave 1 fixture](../TECH-STACK.md#postgresql-and-deployment-evidence) ran against PostgreSQL 18.7 and exercised SQLx migration rerun, transaction visibility and notification. It establishes the target engine and selected primitives. Owner approval of this ADR and the linked contracts, isolated Wave 2 DDL/invariant results and later implementation concurrency, crash/restart, artifact durability and clean restore evidence remain required. Retention/TTL and backup targets, Git worktree evidence and supported process enforcement have their own evidence and approval gates.
