# ADR-0003 — Security and recovery

- Status **Proposed**, pending owner approval and independent review
- Date 2026-11-27
- Decision owner Agent Workspace owner
- Addresses TBD-04, TBD-08 and the security, durability and privacy portions of TBD-02, TBD-03, TBD-09 and TBD-14
- Sources [Concept revision 2](../../../AGENT-WORKSPACE-CONCEPT.md), [DEC-005, DEC-007–011](../../../DECISION-LOG.md), [open questions](../../00-governance/OPEN-QUESTIONS.md), [ADR-0001](ADR-0001-TECH-STACK.md)

## Decision

Authorize every operation and disclosure in a single shared domain. Use explicit workspace principals, tenant-qualified relationships and narrow current credentials. Authenticate browser sessions and separate machine credentials. A scoped agent or service never inherits unbounded human privilege. Keep external LLM subscription credentials outside Hub. Record auditable authorization changes, effects and recovery with minimized private data. [Permissions](../../05-reliability-security/PERMISSIONS.md), [threat model](../../05-reliability-security/THREAT-MODEL.md), [privacy](../../05-reliability-security/PRIVACY-TELEMETRY.md)

Use the workspace clock as the commit, authorization and replay fence. In one commit update canonical effects, operation receipts, lease/fencing and significant audit/outbox records. Grant exclusive execution only after atomic readiness, scope and resource checks. Require exact authority and generation on protected writes, including runnerless work. Serialize revocation against mutation and outbound disclosure. Recover expired work and aged jobs deterministically, and reconcile unknown external outcomes before retry. [Concurrency](../../05-reliability-security/CONCURRENCY-SPEC.md), [recovery](../../05-reliability-security/RECOVERY-SPEC.md)

Use workspace-namespaced content-addressed storage with bounded validated staging, durable verified bytes before publication, and same-digest publication/collection serialization and persisted delete state. Bind event snapshots and replay to the same committed position and current visibility epoch. Use authorized resync when projection compatibility or replay retention is lost. Capture consistent database and required artifact backup generations, renew restore credentials and incarnation, and test links, leases, deduplication and external-effect reconciliation before production cutover. [Storage and retention](../../05-reliability-security/STORAGE-RETENTION.md), [backup and restore](../../05-reliability-security/BACKUP-RESTORE.md)

## Open-question dispositions

| Question | Contract disposition | Pending observed evidence |
| --- | --- | --- |
| OQ-002 | Direct runnerless clients can obtain a finite lease and explicitly renew. Manual assignment remains routing and access follows ACL. Only current fenced authority can publish canonical attempt effects. Separate salvage holds late or non-owner proposals. | Runnerless lifecycle and an old owner rejected after expiry/reassignment, E2E-02/07/21. |
| OQ-003 | Apply the owner's precedence decision. Same-worktree overlap blocks unless policy allows an exact audited override. Distinct verified worktrees receive an integration-risk warning even on the same branch. Missing/stale identity cannot establish independence. | Real checkout identity/path tests across supported Git/OS modes, E2E-06. |
| OQ-004 | Apply the owner's scheduling hold decision. Held work blocks all new assignment and claim and cannot publish completion. A retained lease stays bounded by the expiry captured at pause and may checkpoint or release. External control requires independent authorized capability and evidence. | Supported and unsupported control, expiry/renewal/cancellation races, E2E-22. |
| OQ-005 | Authorized snapshot and replay boundary share the workspace fence. Cursor binds identity, scope, visibility and restore incarnation. Replay sends an at-least-once filtered subsequence and durable recipient ACK is separate. | Concurrent snapshot, retention/replay, duplicate, auth change and restart checks, E2E-11/16/19. |
| OQ-006 | Revocation is effective at durable commit, including cached outcomes and every protected network handoff. Exact affected credentials and leases end and authorized recovery remains available. Already handed off bytes and external effects require separate accounting. | In-flight mutation/renewal, open downloads/streams, descendant policy changes and authorized replacement checks, E2E-07/10/16/20. |

## Trade-offs and alternatives

| Option considered | Disposition |
| --- | --- |
| Client coordination or identity caching across revocation | Use server checks and the database fence. This costs lock traffic per mutation and bounded disclosure and needs representative concurrency/load testing. |
| Global event order, cursor as durable ACK, or event publication outside commit | Provide workspace order, consumer deduplication and explicit recipient ACK. Durable rows remain available across lost notifications and restarts. |
| Unbounded task ownership or physical locks implied by database state | Use finite leases and explicit enforcement capability where tested. An unsupported local control degrades to authorized coordination. |
| Cross-workspace content deduplication or public digest URLs | Use workspace-local namespaces and authorized artifact metadata. This spends more disk and avoids tenant disclosure paths. |
| Independent DB and artifact copies, or treating successful copy as a tested backup | Capture under a shared barrier with holds, then require clean restore drills and explicit external reconciliation. |

## Evidence and release

Wave 1 tested dependency primitives and isolated PostgreSQL transactions and notifications. Auth linearization, concurrent product invariants, production deployment/storage, approved retention/SLO targets and timed restore are `NOT_RUN` at contract drafting. Approve this contract separately from the evidence required to release it. OQ-007 remains a production quota evidence blocker. This ADR grants no provider integration, lifecycle or scope enforcement claim. [Stack evidence](../TECH-STACK.md), [provider evidence](../../04-integrations/PROVIDER-COMPATIBILITY.md), [release gates](../../../AGENT-WORKSPACE-CONCEPT.md#44-production-ready-definition-of-done-and-release-gates)
