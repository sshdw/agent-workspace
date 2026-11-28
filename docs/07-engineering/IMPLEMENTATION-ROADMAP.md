# Implementation roadmap

Status **Draft** · Owner **Engineering lead (Participant 1)** · Revision **1** · 2026-11-28  
Requirements [Concept §§44–50](../../AGENT-WORKSPACE-CONCEPT.md#44-production-ready-definition-of-done-and-release-gates), [DEC-001–011](../../DECISION-LOG.md), [traceability](../00-governance/REQUIREMENT-TRACEABILITY.md), [change control](../00-governance/CHANGE-CONTROL.md).

## Delivery gates and dependencies

[Task registry](TASK-REGISTRY.md) owns the package IDs and hard runtime dependency edges. Stage numbers identify outcomes. A higher-numbered package can start approved, independent preparation when its inputs are known. Only merge the product path once its runtime prerequisites are integrated. Stage 0 owner approval and [package readiness](TASK-REGISTRY.md#package-readiness) precede changes to product code. The [repository structure](../02-architecture/REPOSITORY-STRUCTURE.md) lists planned product roots.

| Stage | Outcome required to exit | PR class baseline |
| --- | --- | --- |
| 0 | Owner-approved required contracts, traceable coverage, isolated contract checks, stack and integration proof with explicit limitations, and verified source provenance. Carry forward the open OQ-007 release blocker. | Complex Heavy for the combined contract and PoC work. Critical for security or recovery boundaries. Routine for mechanical document work. |
| 1 | Reproducible Rust workspace and CI, strict configuration and health, isolated PostgreSQL migrations/tests, and a verified local authentication baseline. | Critical |
| 2 | Workspace/project isolation, invitations and grants, token authorization and revocation, durable Registry, sessions, and lineage. Cross-tenant denial and independent provisioning tested. | Critical |
| 3 | Real REST, remote and stdio MCP, CLI, and runnerless registration-to-result smoke with two independent exercised clients. Preserve actual versions, modes and capabilities. | Complex Standard for transport; Critical for the pulled-forward authority/fence transaction. |
| 4 | Canonical task graph and readiness, deterministic Scheduler, lock sets, overlap and audited overrides, plus concurrent claim and cycle tests. | Complex Heavy |
| 5 | Durable inbox and replay, leases/fencing, checkpoints, safe recovery, idempotency, job retry and failure injection. Begin development dogfooding after both clients can use this shared slice. | Complex Heavy; Critical for scoped Runner process handling or revocation/recovery boundaries. |
| 6 | All basic Knowledge kinds, versioned context, authorized search and folders, durable artifact storage and verified recovery evidence. | Complex Standard for Knowledge, Critical for byte publication and download. |
| 7 | Pools, both required window formats, unknown and stale semantics, quotas, budgets, alerts, safe Scheduler integration, and a verified production provider path. OQ-007 governs live evidence. | Complex Heavy |
| 8 | Local Git provenance and safe worktree operations, exact-version review, and reconciliation of ambiguous Git/API effects. | Complex Heavy for local Git and external effects; Complex Standard for routine review/link flows. |
| 9 | Real HTTPS SPA workflows including offline/resync, Usage, audit, and capability-aware controls. | Complex Standard; use the higher class where a security boundary changes. |
| 10 | Two people on different machines use distinct harnesses on one existing Git project. Test adapter isolation and operation without AI orchestration. | Complex Heavy |
| 11 | Complete product acceptance, security, compile/platform matrix, migration, load/soak and operational drills including rollback and clean restore. | Critical |
| 12 | Version-matched reproducible release, verified install/upgrade/rollback and compatibility documentation, evidence and explicit release authorization. | Critical for release/cutover. Routine may apply to document housekeeping outside that gate. |

## OQ-008 · Early task and reliability work

The [OQ-008 entry](../00-governance/OPEN-QUESTIONS.md#oq-008--sequence-the-stage-3-4-and-5-dependencies) tracks approval of this partition. [OpenAPI](../03-contracts/openapi.yaml), [state machines](../03-contracts/STATE-MACHINES.md), [permissions](../05-reliability-security/PERMISSIONS.md), [concurrency](../05-reliability-security/CONCURRENCY-SPEC.md) and [recovery](../05-reliability-security/RECOVERY-SPEC.md) supply all semantics.

1. **TASK-03 prerequisite patch.** Extend TASK-02 current authority with the minimum task domain path, using a project with a valid no-dependency/no-lock task and permitted context. Implement real create/read/context/claim/start/publish operations, a database-time lease/revision/generation, exact actor/session/credential binding, transactional audit/outbox, and same-key mutation receipts. Use the actual claim and result invariants from the first real smoke. A policy requiring missing feature dependencies or controls can only pass when the corresponding real requirements are satisfied. Exercise replays and stale writes before transport smoke.
2. **TASK-03 integration patch.** Connect CLI, stdio and HTTP MCP, and REST to that same domain path. Verify registration, negotiated capabilities, context, claim, start and immutable result readback with two genuinely exercised independent clients. End the smoke at recorded result, with completion subject to the canonical review and policy contract. Record the broader cross-machine E2E-01 in Stage 10.
3. **TASK-04.** Extend the existing claim path with complete DAG/readiness, scheduling, resource set and conflict policy. Keep edits serialized with the existing hooks for ownership, receipts and outbox. Include immediate late-write rejection on an expired deadline in the claim contract from Stage 3. Stage 4 verifies concurrent exclusive acquisition and graph correctness.
4. **TASK-05.** Extend the same transaction and records with renew/expiry processing, full replay and ACK, handoff, checkpoint, recovery state, jobs, retry/DLQ and Runner boundaries. Initially accept and recover authoritative records already accessible, expose missing/unknown byte or external evidence explicitly, and retain a blocker where unsafe. TASK-06 wires validated/authorized byte and context evidence. TASK-08 wires local Git patch capture and external-state reconciliation. Full E2E-08 uses these later working paths and qualified real data. No fixture is a live capability or release pass.

## Two-person sequencing

Participant 1 stewards contracts, decisions and integration and owns foundation, coordination, reliability, usage and production gates. Participant 2 starts approved packages, owns identity, gateway, Knowledge/artifacts, Git/reviews and the SPA, and runs acceptance with Participant 1. These are accountable roles for planning. Assign an actual human and a separate eligible reviewer in each PR.

After TASK-03 lands, Participant 1 can extend domain coordination while Participant 2 prepares SPA views against reviewed fixtures or a separate branch. Integrate real SPA workflows after its runtime dependencies. After TASK-05, Participant 2 can build secure artifacts/context while Participant 1 develops quota formats and policy against existing typed interfaces. Keep scope disjoint and sequence shared registries/migrations explicitly. Begin local Git read/capture preparation after its interfaces are approved, then integrate proof against TASK-06 before relying on uploaded evidence. Stage 10 may start development dogfooding as soon as the §45 minimum works. Its acceptance and Stage 11 require the complete declared release scope.

One writer per branch or worktree, with an explicit file scope and interface owner. Resolve a contract collision through change control before dependent work resumes. Keep deployment, destructive operations and architecture approvals with authorized humans. [Workflow](AGENT-WORKFLOW.md) · [routing](MODEL-ROUTING.md) · [acceptance](ACCEPTANCE-CRITERIA.md).
