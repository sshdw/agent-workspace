# Data flows

- Status: proposed Stage 0 foundation
- Owner: Stage 0 architecture owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept §§5, 12–17, 22–35, 39–43](../../AGENT-WORKSPACE-CONCEPT.md)

| Flow | Boundary and persisted outcome | Failure and replay |
| --- | --- | --- |
| Sign-in and scoped registration | Hub establishes a human session or checks a scoped API token. Workspace and project authorization is derived from canonical grants. Agent lineage and session identity are bound server-side. | A revoked capability never becomes an authorization grant. Revocation is checked for streams and pending mutations. |
| Claim, checkpoint and handoff | Normalize target and actor, acquire transactional coordination, verify readiness, permission, hold, expected revision, generation and resources. Persist exclusive claims and domain events with audit. | Duplicate requests use canonical idempotency. Expired or stale fence cannot commit. Recover from the latest authorized checkpoint or report incomplete recovery. |
| Search and context | Resolve requested scope, ACL and related references before selecting relevant material and authorized source versions. | Filter before aggregation. Unknown and withheld state must not expose inaccessible relationships. |
| Artifact upload and attachment | Stage bytes privately, validate size and digest, publish physical bytes safely, then make logical references visible under authorization. | Retry an authorized idempotent operation and reconcile staged files. Download resolves the logical record before accessing bytes. |
| Event stream and snapshot | Select a tenant view with current authorization. Cursor defines a workspace event position. ACK belongs to its documented consumer operation. | Reconnect may replay duplicates. A stale cursor requires authorized coherent snapshot and resume. Revoke prevents future delivery. |
| Git or external operation | Hub records intent and verified observation; participant tools own the local Git repository and command result. | Determine unknown side effects before safe retry. Hand-entered links retain their provenance. |
| Quota observation and scheduling | A supported, authorized local source may report normalized observations under a pseudonymous pool identity. Pool limits drive truthful eligibility and auditable recommendations. | Freshness is independent of reset. Missing telemetry stays unknown, and an exhausted pool never causes paid bypass. |
| Human pause | Authorized hold blocks new assignment and claim in the same transaction that changes scheduler eligibility. | The incumbent follows the canonical lease policy. A process action requires a separate supported control. |
| Backup and recovery | Operations capture database state plus referenced bytes and protected configuration. Restore verifies consistency before reopening admissions. | Repair or quarantine missing blobs and prevent restored leases or operation IDs from granting unintended writes. |

[Wire contract](../03-contracts/API-SPEC.md) · [Domain events](../03-contracts/EVENT-SCHEMA.md) · [Recovery](../05-reliability-security/RECOVERY-SPEC.md)
