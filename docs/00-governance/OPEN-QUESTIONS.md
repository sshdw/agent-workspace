# Open questions and blockers

| Field | Value |
| --- | --- |
| Status | `draft` |
| Revision | 1 |
| Date | 2026-11-27 |
| Accountable owner | Product owner |
| Coverage | Stage 0, Wave 0 audit of concept revision 2 and DEC-001 through DEC-011 |

`Conflict` identifies incompatible source wording. `Contract gap` identifies behavior the approved sources leave undetermined. `Roadmap dependency` identifies a prerequisite that the implementation plan must make explicit. `Evidence gate` identifies a claim or release criterion that requires a real run. Wave numbers identify the proposed Stage 0 routing. Stage numbers retain their meaning in the [concept §50][concept].

Use the issue IDs below in dependent drafts and task packages. For a conflict or material policy choice, the product owner records the agreed change or interpretation before the affected work proceeds. For contract research, the assigned role prepares evidence and obtains approval for the dependent contract. Record the named owner, disposition, date, ADR or approved contract revision, evidence, and dependent task IDs at closure. The roles below are proposed assignments. The [concept §§0, 44, 46–49, 52][concept], [decision log][decisions], and [handoff §§3–4][handoff] govern scope and approval. The full §44 v1.0 scope and E2E-01 through E2E-25 remain the release gate under DEC-002.

## Questions requiring a decision or contract

### OQ-001 — Align technology wording with the approved decisions

**Disposition: resolved on 2026-11-27.** The product owner approved aligning the concept with DEC-001, DEC-004, DEC-006–008, and DEC-010. The previous concept left several adopted choices open, including storage and realtime transport in §42. The [canonical concept][concept] records the approved baselines in §§5, 38, 39, 42, and 52. The [decision log][decisions] retains the decision history.

Implementation details remain open under TBD-01–05 and TBD-12. The English concept is the sole normative concept. The Russian concept file is a non-normative reference.

### OQ-002 — Define ownership for a basic or manual client

**Wave 2 design disposition.** The selected conservative design is recorded in [ADR-0003](../02-architecture/ADR/ADR-0003-SECURITY-AND-RECOVERY.md). Independent foundation review and the observed runtime evidence below remain separate gates.

**Contract gap.** Concept §6 allows a bridge or explicitly manual assignment for clients without background heartbeat. Sections 13–14 require a lease for `claimed` and `working` and distinguish assignment from exclusive ownership. Section 26 allows an explicit renew operation. These can coexist, but the sources do not define what a client that cannot renew may do with an assignment or what happens when it attempts a protected mutation after disconnect. DEC-005 requires access without a Runner. [Concept §§6–7, 13–14, 24, 26, 36, 44 E2E-02–04/07/21][concept] · [DEC-005][decisions]

**Blocking impact.** Stage 3 client workflows and the task, auth, lease, and recovery contracts need the same definition of who can execute and publish work. An unresolved interpretation can silently bypass fencing or make Basic support depend on a Runner.

**Options to evaluate.** Allow direct, bounded leases with explicit client renew and treat non-renewing manual assignment as routing and human coordination. Alternatively, require a supported bridge or an authorized, supervised workflow for exclusive execution and define separately which manual reports can be accepted as evidence. Both options require a current ownership proof for protected writes and honest availability reporting.

**Owner and closure.** Task and reliability contract owner, Wave 2 with integrations in Wave 3. Approve the state/permission map for manual assignment, claim, renew, checkpoint, result, review, expiry, and reassignment, including operations open to an assigned participant without a lease. Acceptance covers direct runnerless claim, explicit/manual renewal or handoff where supported, lease expiry without a heartbeat, and rejection of a stale owner's protected writes.

### OQ-003 — Decide precedence for overlapping paths in different worktrees on the same branch

**Owner decision approved on 2026-11-27.** See [ADR-0004](../02-architecture/ADR/ADR-0004-DOMAIN-BOUNDARIES.md) for the binding policy. Detailed contracts and verification remain tracked below.

**Policy ambiguity.** DEC-011 specifies a block or audited override in the same `worktree/branch` and a warning in different worktrees. Those descriptions overlap when worktree identities differ and the declared branch identity matches, such as observations from separate clones or hosts. Section 15 separates local-access collision from integration risk and leaves identity and policy to the contract. The sources leave precedence in this case unresolved. [Concept §§12, 15, 22, 26, 44 E2E-06][concept] · [DEC-009, DEC-011][decisions]

**Blocking impact.** Resource overlap, exact Git/worktree semantics, lock enforcement, conflict warnings, and override UI have different behavior depending on which rule wins.

**Contract follow-through.** Define missing, detached, stale, and untrusted Git metadata behavior in the resource and Git contracts. Preserve the distinction between advisory Hub coordination and verified physical enforcement.

**Owner and closure.** Product owner with the Git and resource contract owner, Wave 2 policy decision and Wave 3 integration evidence. Approve a repository/worktree/branch identity and overlap matrix covering same and different path scopes, hosts, case and symlinks, stale or missing evidence, authorized override, and lease release. Verify representative same-worktree and cross-worktree cases with real Git before attesting integration behavior.

### OQ-004 — Specify task pause and external process control

**Owner decision approved on 2026-11-27.** See [ADR-0004](../02-architecture/ADR/ADR-0004-DOMAIN-BOUNDARIES.md) for the binding policy. Detailed contracts and verification remain tracked below.

**Contract gap.** Concept §38 exposes a task pause action and separate capability-gated external pause/stop/kill/launch. Section 13 has no `paused` state or pause transition. Section 24 describes behavior when a managed runner's authorization expires without supplying a task-pause contract. Acknowledgment of a process-control request is distinct from evidence of process state. [Concept §§6–7, 13, 24, 26–27, 38, 44 E2E-22][concept] · [DEC-005][decisions]

**Blocking impact.** `STATE-MACHINES.md`, the API, permissions, Runner behavior, and the Human UI need consistent lease and resume semantics. Unsupported process control must still leave a usable coordination action.

**Contract follow-through.** Specify the authorized hold transition, the incumbent lease operations, and the recovery or release path. Verify process control independently for each managed client.

**Owner and closure.** Product owner with the task contract owner, Wave 2 semantics and Wave 3 capability mapping. Approve task pause/resume authority, effects on leases, generations, locks, assignments and checkpoints, the behavior on reconnect and concurrent cancel/expiry, and the separate requested/acknowledged/confirmed/failed/unknown lifecycle states. Acceptance includes a supported and an unsupported process-control path, and demonstrates the allowed coordination action in the unsupported case.

### OQ-005 — Define the replay and snapshot boundary

**Wave 2 design disposition.** The selected conservative design is recorded in [ADR-0003](../02-architecture/ADR/ADR-0003-SECURITY-AND-RECOVERY.md). Independent foundation review and the observed runtime evidence below remain separate gates.

**Contract gap.** DEC-010 selects SSE and cursor replay over the durable outbox. Section 28 also requires explicit snapshot/resync after cursor retention expires, at-least-once deduplication, a bounded ordering guarantee, permission-aware delivery, and a contract for ACK. Neither source fixes the atomic relationship between the snapshot and the resume position, nor the corresponding authorization and protocol behavior. [Concept §§16–17, 23–24, 28–29, 39, 42, 44 E2E-11/16/19][concept] · [DEC-007, DEC-010][decisions]

**Blocking impact.** Event schema, API, client reconnect, inbox processing, and outbox retention can otherwise disagree or lose changes at the handoff from snapshot to replay. Accepting an SSE cursor as a task/inbox ACK would conflate distinct guarantees.

**Contract work.** Define the authorized stream scope, cursor binding and validity, outbox/event ordering domain, and a snapshot with a resume position that is consistent under concurrent writes. Define duplicates, checkpoints, ACK where required, expired/unknown cursors, reconnect/backpressure, permission and subscription changes, and snapshot versus delta errors. Determine how retention and recipient-specific processing interact without implying global event ordering.

**Owner and closure.** Events contract owner, Wave 2 protocol and transaction rules with Wave 3 consumer behavior. Approve compatible `EVENT-SCHEMA.md`, `API-SPEC.md`, `CONCURRENCY-SPEC.md`, and retention rules. Require tests for connected and disconnected clients, a concurrent commit during snapshot, cursor expiry, duplicate delivery, revoked access, and Hub restart, with no silent gap or unauthorized disclosure.

### OQ-006 — Bind revocation, fencing, and recovery

**Wave 2 design disposition.** The selected conservative design is recorded in [ADR-0003](../02-architecture/ADR/ADR-0003-SECURITY-AND-RECOVERY.md). Independent foundation review and the observed runtime evidence below remain separate gates.

**Contract gap.** DEC-008 requires instant agent API-token revocation. Section 9 requires halting new grants, invalidating affected credentials and leases by policy, preserving audit, and offering recovery. Sections 26–29 specify fenced writes and reconciliation for ambiguous external effects. The sources leave the invalidation boundary for in-flight operations, multiple credentials and sessions, delegated identities, and connected streams to contract design. [Concept §§9–11, 17, 24, 26–29, 39, 43, 44 E2E-07/10/16/19–20][concept] · [DEC-005, DEC-008][decisions]

**Blocking impact.** Permission revocation cannot be specified independently of active claims, locks, recovery, search/export/download, queued messages, and event replay. Hub revocation and a verified external process stop are different state changes.

**Contract work.** Specify whose authority each session, delegated identity, task attempt, and grant depends on, with separate policies for token replacement, token revocation, member removal, and reassignment. Define the authoritative revocation point and serialize or revalidate affected operations, including idempotent result replay. Specify fence invalidation, lock treatment, new authorized recovery, partial package access, salvage, stream cut-off and external reconciliation. Full revocation cannot rely on cache expiry or grace periods for protected writes.

**Owner and closure.** Security contract owner with the reliability owner, Wave 2. Approve `PERMISSIONS.md`, `CONCURRENCY-SPEC.md`, and `RECOVERY-SPEC.md` together. Require observed authorization and concurrency tests for revocation racing renew and write, already-open stream or download, indirect and cross-workspace references, and reconnect with the old generation. Confirm recovery and history remain available to an authorized replacement and that unconfirmed external effects stay unknown.

### OQ-007 — Resolve the quota release evidence target

**Stage 0 disposition (partial) — 2026-11-28.** Antigravity CLI **1.5.19** on Windows (owner Google sign-in) produced **live** Five Hour and Weekly quota rows via `agy -p "/usage"` with reproducible output in [provider evidence](../04-integrations/PROVIDER-COMPATIBILITY.md) and `verification/provider-quota/check-antigravity.ps1`. Stage 0 **live window observation** for the DEC-003 Antigravity pilot is **satisfied**. **Remain open until product closure:** (1) first **Hub** production adapter and owner sign-off (TASK-07), (2) **E2E-25** on the real product path, (3) **Claude Code** status-line live probe `NOT_RUN`, (4) **Codex** App Server remains non-production for telemetry, (5) status-line JSON bucket mapping `UNVERIFIED` for automated ingest. Section 35 two-person and §44 release gates still apply to **v1.0 production**, not Stage 0 documentation. [Concept §§8, 30–35, 44 E2E-01/03/14/15/25, 50][concept] · [DEC-002, DEC-003][decisions]

**Pending evidence gate and acceptance interpretation.** Section 30 requires both window **formats** in the platform contract. Section 35 requires a two-person scenario with one confirmed telemetry tool and one client with unknown quota at **release**. Section 44 requires a verified provider adapter and real E2E-25 integration evidence at **release**. DEC-003 keeps Codex and Antigravity as pilot harnesses.

**Blocking impact.** Product **release** and first-adapter **production** claims remain blocked on TASK-07, E2E-25, and owner acceptance policy. Stage 0 implementation readiness is **not** blocked by the remaining OQ-007 product gates.

**Wave 1–2 evidence.** Codex CLI 0.157.1 App Server returned both windows locally; OpenAI labels that route experimental and **unsupported for production** workloads. Wave 2+ contracts assume honest `unknown`/`stale` when sources are missing.

**Live follow-up (owner, 2026-11-28).** See [PROVIDER-COMPATIBILITY.md § Google Antigravity](../04-integrations/PROVIDER-COMPATIBILITY.md#google-antigravity) for redacted percents, resets, and commands. Do not store provider tokens or account identifiers in the Hub.

**Options for owner review (product).** Approve Antigravity print-mode `/usage` (or status line when verified) as the first production telemetry source for TASK-07; or require status-line JSON before adapter approval; or split windows across approved sources with explicit matrix entries. Claude Code may supply an independent corroboration path once probed.

**Owner and closure (product).** Provider evidence owner with product owner sign-off closes OQ-007 when: approved adapter shipped, E2E-25 passes on supported path, release checklist row 3 green, and any remaining `NOT_RUN` sources are explicitly accepted or out of scope via DEC-002 change control.

### OQ-008 — Sequence the Stage 3, 4, and 5 dependencies

**Roadmap dependency.** Section 50 already allows Stage 3 to use an approved subset of Stage 4 task contracts. Stage 3's registration-to-result smoke test and Stage 4's atomic claim still depend on the authorization, lease/generation, state change, and durable-event rules elaborated under Stage 5. Stage 5 recovery uses confirmed artifacts and Git evidence when present, while Stage 6 owns the full artifact and context surface and Stage 8 expands Git integration. This is a partitioning question within the approved behavior. [Concept §§4, 12–16, 19–20, 24–29, 44 E2E-01–02/04/07–11/19, 45, 47, 50][concept] · [DEC-005, DEC-007, DEC-010][decisions] · [Handoff §§1, 3–4][handoff]

**Blocking impact.** Integration smoke, full task coordination, or durable recovery may be scheduled before their canonical prerequisites. An alternate early implementation would create incompatible behavior for real clients.

**Proposed sequencing.** Pull forward a minimal approved task and reliability slice into the Stage 3 prerequisite set and use the same domain operations and transaction boundaries for the Stage 4 extension. Specify at which stage each real flow first claims authorization, atomic ownership, fencing, and durable outbox guarantees. Define the minimal Stage 5 recovery boundary for accessible evidence and truthful partial recovery, then attach later artifact, quota, and Git acceptance dependencies as applicable. Test fixtures may cover later edges under §47 with explicit status and scope.

**Owner and closure.** Engineering roadmap owner, Wave 2 canonical boundaries and Wave 4 task graph. Approve task IDs and dependency edges for Stage 3 smoke, Stage 4 coordination, and Stage 5 reliability, with positive and negative acceptance tests and explicit Stage 6–8 dependencies where needed. Stage 3 preparation must cite the approved canonical subset before implementation. Apply the Stage 0 approval gate in the handoff and the package-level `ready` criteria in §47.

### OQ-009 — Set the supported lifecycle floor for v1.0

**Roadmap wording ambiguity.** The §50 optional row broadly lists lifecycle management. DEC-005 requires lifecycle management for supported CLI processes in the optional v1.0 Local Runner. Section 44 limits technical process controls to supported integrations, and §38 requires honest reporting for unsupported controls. The uncertainty is which concrete lifecycle actions and OS/harness modes meet DEC-005, and which additional lifecycle functions the optional row anticipates. [Concept §§6–8, 24, 38, 44 E2E-03/22–23, 50–52][concept] · [DEC-002, DEC-005][decisions]

**Blocking impact.** The support matrix, Runner task packages, and release checklist need a verified baseline with explicit capability boundaries. Presence, receipt of a control request, and confirmation of external process state remain distinct.

**Owner and closure.** Integration contract owner, Wave 1 capability evidence, Wave 3 integration contract, and Wave 4 roadmap wording. Approve a distinct v1.0 Runner baseline and optional extensions using `CAPABILITIES.md`, `PROVIDER-COMPATIBILITY.md`, and verified lifecycle tests for each declared client version, OS, and mode. Retain direct runnerless workflows and advertise `scope.enforce` only for confirmed enforcement. Record unsupported controls and coordination fallback behavior.

## Stage 0 TBD triage

The rows track outstanding detail and evidence. The decision references point to the existing approved baselines. An entry remains open until the applicable evidence and approval are linked. A later implementation test can be a release gate while its contract and acceptance plan close in Stage 0. [Concept §§44, 46–50, 52][concept] · [Decision log, remaining TBDs][decisions] · [Handoff §3][handoff]

| ID | Open work and routing | Proposed owner | Closure and dependent work |
| --- | --- | --- | --- |
| TBD-01 | Waves 1–2, dependency and toolchain selection within DEC-006. OQ-001 records the approved wording alignment. | Architecture owner | `TECH-STACK.md` and ADR with exact versions, package tooling, dependency evidence, and runnable compatibility spike. Required by foundation build, CI, and repo layout. |
| TBD-02 | Waves 1–2, transaction, DDL and migration strategy, durable outbox/DLQ and content-addressed FS details under DEC-007. See OQ-001 and OQ-005. | Storage and events owner | Storage ADR, `DATABASE-SCHEMA.md`, concurrency and crash/restart/restore evidence against selected storage, and the artifact publication/cleanup boundary. Required by claims, events, artifact integrity, and backup. |
| TBD-03 | Waves 2–3, concrete deployment, target environments, hardening, and capacity assumptions under DEC-001. | Operations owner | Approved topology/runbook and threat model for TLS, install, secrets, recovery, and environment separation. Required by foundation configuration and production deployment. |
| TBD-04 | Wave 2, identity and ACL matrix, token/session lifetimes, rotation, immediate revocation boundaries, CSRF/rate limits, and agent delegation under DEC-008. See OQ-006. | Security contract owner | `PERMISSIONS.md`, `THREAT-MODEL.md`, and auth tests for last owner, expired/revoked credentials, delegate scope and isolation including bulk/search/replay. Required by auth, all protected APIs, and recovery. |
| TBD-05 | Waves 2–3, wire schemas, REST, event envelope/ACK, MCP, CLI, SDK and compatibility under DEC-010. See OQ-002, OQ-005 and OQ-008. | API contract owner | Versioned OpenAPI and event/error/capability schemas with pagination, revision and idempotency semantics, tested negotiation, and consistent domain actions through each transport. Required by Stage 3 and the SPA. |
| TBD-06 | Wave 1, official telemetry sources and windows for the pilot targets and supported alternatives under DEC-003. See OQ-007. | Provider evidence owner | Official evidence, a reproducible sample/test per claimed provider version and mode, redacted provenance and reset semantics, approved coverage disposition, and compatibility/Usage spec. Required by Stage 7 adapter work and the E2E-25 release gate. |
| TBD-07 | Waves 1 and 3, capability IDs, Runner protocol, heartbeat, reconnect, lifecycle and enforcement per harness/OS under DEC-005. See OQ-002, OQ-004 and OQ-009. | Integration contract owner | Approved versioned integration/capability contracts and per-mode evidence or explicit unsupported status, including isolated adapter failure and direct client access. Required by Stage 3 clients and Stage 5 Runner behavior. |
| TBD-08 | Waves 2–3, lease/heartbeat/checkpoint limits, renew rules, retry/backoff, unknown-outcome reconciliation, deduplication and retention. See OQ-002, OQ-005, OQ-006 and OQ-008. Proposed defaults pending owner approval are listed in [ADR-0011](../02-architecture/ADR/ADR-0011-P1-AUDIT-RECOVERY-CONTROLS.md): lease 120 s, absolute ceiling 12 h, heartbeat 30 s, missed-heartbeat presence 90 s, expiry scan ≤15 s, job claim 60 s, job retry 5 attempts from 1 s to 60 s, checkpoint 3 min / 256 KiB / 64 refs, DLQ 90 days, audit 365 days. | Reliability contract owner | Approved concurrency and recovery contracts, bounds justified by tested failure cases and SLO/RPO assumptions, including stale workers, missing artifacts and unknown external effects. Required by claims, handoff, outbox and recovery. Owner approval of the proposed defaults is still required. |
| TBD-09 | Waves 2–3, resource path/repository/worktree identity, overlap policy and optional host API verification under DEC-009/011. See OQ-003. | Git and resource contract owner | Contract and Git evidence for path/worktree overlap, audited override, stale metadata, safe recovery/rollback and reported versus confirmed PR/CI/merge. Required by Stage 4 resource locks and Stage 8 Git. |
| TBD-10 | Waves 2–3, pool identity/visibility, freshness and attribution of observations, thresholds, budgets and deterministic Scheduler policy. Depends on OQ-007 for verified source semantics. | Usage contract owner | `USAGE-QUOTA-SPEC.md` and privacy rules with deduplication, shared-pool mapping, scheduler tie-breakers and eligibility for unknown/stale/exhausted inputs, checkpoint/handoff and billing authorization tests. Required by Stage 7 and Stage 9 Usage. |
| TBD-11 | Wave 2, Knowledge/Decision approvals, supersession and context budget, and DEC-011 review gate detail. | Knowledge and review contract owner | Approved state, version and actor rules with stale context, out-of-scope data, independent reviewer and changed-result tests. Define mandatory context resync and old-approval invalidation. Required by Stages 6 and 8. |
| TBD-12 | Wave 3, SPA UX design, information architecture and realtime controls within DEC-004. See OQ-004 and OQ-005. | Frontend contract owner | Approved UI/UX, design system, flows and interaction states covering offline/resync, capability limits, insufficient permissions and incomplete recovery. Required by UI implementation and acceptance. |
| TBD-13 | Wave 1, OSS evidence, dependency and project license review. | Architecture owner with product owner license approval | `REFERENCE-IMPLEMENTATIONS.md` with primary URLs, exact commits/versions and paths, checked LICENSE/NOTICE, validation and adaptation decisions, plus an approved project license. Required before dependent reuse and distribution. |
| TBD-14 | Waves 2–3, retention, privacy, SLO/capacity, backup consistency and RPO/RTO. See OQ-005 and OQ-006. | Operations and privacy contract owner | Approved policies and measured targets or explicit target/evidence gates, test plan for isolated restore with artifacts and invalidated/reconciled leases, and service and incident runbooks. Required by operational acceptance and the release gate. |
| TBD-15 | Waves 3–4, actually supported optional features and SDK releases within DEC-002. See OQ-007 and OQ-009. | Product owner | Approved `RELEASE-SCOPE.md` and task/acceptance trace distinguishing mandatory §44 behavior from optional extensions, with integration status tied to evidence. Required by release checklist and Wave 5 readiness audit. |

[concept]: ../../AGENT-WORKSPACE-CONCEPT.md
[decisions]: ../../DECISION-LOG.md
[handoff]: ../../HANDOFF.md
