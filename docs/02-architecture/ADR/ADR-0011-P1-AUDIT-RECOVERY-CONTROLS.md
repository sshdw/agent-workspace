# ADR-0011 — Timeline, audit, DLQ, recovery, salvage, controls and TBD-08 defaults

- Status: proposed contract decisions for owner approval; this text is pending review
- Owner: Product owner
- Revision: 1
- Date: 2026-12-27
- Requirements: [`listTimeline`, `listAudit`, `exportAudit`, `listDeadLetters`, `redriveDeadLetter`, `reconcileTaskRecovery`, `proposeSalvage`, `decideSalvage`, `listAgentControls`, `getAgentControl`, `requestAgentControl`, `reportAgentControl`](../../03-contracts/openapi.yaml), [permissions](../../05-reliability-security/PERMISSIONS.md), [recovery](../../05-reliability-security/RECOVERY-SPEC.md), [state machines](../../03-contracts/STATE-MACHINES.md), [change control](../../00-governance/CHANGE-CONTROL.md), [TBD-08](../../00-governance/OPEN-QUESTIONS.md)

This ADR records explicit contract decisions. It mounts no route, writes no product code and changes no applied migration. Later implementation must follow these predicates. TBD-08 numbers below are **proposed defaults** and stay unapproved until the owner accepts them.

## Context

Sixteen OpenAPI operations remain unmounted. Eight of them were blocked by missing contract predicates rather than by an absent table alone:

- `listTimeline` reused `AuditRecordPage`. `AuditRecord.request_id` was required, while `aw.audit_records` stores `correlation_id` and current writers do not persist the ingress request UUID.
- `listAudit`, `exportAudit`, `listDeadLetters` and `redriveDeadLetter` lacked an explicit action matrix. Export had to reuse the authorized audit projection and itself be audited. Redrive had to keep event identity and refuse a competing retry.
- `reconcileTaskRecovery`, `proposeSalvage` and `decideSalvage` lacked exact state, ownership and quarantine predicates. Salvage acceptance could be misread as applying a patch to canonical work.
- Agent process controls have no verified harness or OS evidence. Unverified pause, resume and force-stop must stay `unsupported`.

The remaining eight operations stay outside this decision: four agent-control routes remain blocked on verified process-control evidence, three integration routes remain P3.1, and `invokeRemoteMcp` remains the debug HTTP MCP fixture.

## Decision

### D7 A — Timeline DTO and request identity

`listTimeline` returns `TimelineRecordPage`, a distinct DTO from `AuditRecordPage`. Timeline is the ACL-filtered activity projection under `events.read`. Audit remains the integrity-controlled security projection under `audit.read`.

`request_id` on both `TimelineRecord` and `AuditRecord` is a required field whose value is a UUID or `null`:

- A non-null value is the real Hub ingress request UUID from `X-Request-ID` for that write.
- `null` is allowed only for a legacy row written before request identity was stored, or for a system or maintenance write that had no ingress request.
- Hub must never copy `correlation_id`, invent a UUID, or reuse another request's identity to fill `request_id`.
- Every new ingress write after the storing migration persists the real request UUID on the audit row created in that transaction.

A later additive migration, not this ADR, adds nullable `aw.audit_records.request_id`. Applied migrations and baseline `schema.sql` stay unchanged here.

### D4 A — Audit, export, dead-letter and redrive matrix

| Operation | Action | Eligible caller | Extra rule |
| --- | --- | --- | --- |
| `listTimeline` | `events.read` | Owner, admin, member, viewer within current visibility; agent or service with an explicit read grant | Distinct from audit. Hidden targets are omitted. For ordinary members/viewers/agents/services, omit `result: "denied"` security denials and redact `actor.session_id` and `actor.owner_id` unless the caller holds `audit.read` or owns that actor. Filters referencing a hidden/restricted `project_id`, `AuditActor` or `AuditEntity` return an empty page (never a `403` or existence oracle). `request_id` follows D7 A. |
| `listAudit` | `audit.read` | Owner, admin, or a designated human auditor with an explicit `audit.read` grant | Target-safe redaction. Agents and services are denied by default. `events.read` grants no audit access. |
| `exportAudit` | `audit.read` | Same callers and projection as `listAudit` | Same filters, ACL, redaction and page shape. Each exported page writes an audit record with the real ingress `request_id` before returning rows; if that audit write fails, fail closed with `503` and return zero rows. Reuse the standard pagination bound (`limit` 1..200) and workspace rate limit. |
| `listDeadLetters` | `audit.read` | Same callers as `listAudit` | Operator-visible DLQ metadata only (`project_id` and `target` included only when visible to the caller). Dead letters bound to restricted projects or targets hidden from the caller are omitted (never disclose hidden payloads, target UUIDs or `safe_reason` strings). |
| `redriveDeadLetter` | `events.redrive` | Designated human operator with a grant for the delivery target | Reason required. Recheck current original-recipient authorization. Hidden/restricted delivery targets or dead letters outside the caller's scope return `404 not_found` (concealing existence); unauthorized visible targets return `403 permission_denied`; dead letters whose original recipient lost access return `422 invalid_reference`. Preserve `event_id`. Agents and services denied. |

Dead-letter status is `dead`, `redrive_queued` or `resolved`. Only `dead` may be redriven. `expected_revision` must match. A second concurrent redrive, or a redrive while status is `redrive_queued`, returns `revision_conflict` or `invalid_transition` and does not enqueue a second retry. Success sets `redrive_queued`, keeps the same `event_id`, issues a fresh execution fence, and audits the action. Unknown external outcome stays `external_outcome_unknown` until reconciled. A later additive migration may add `aw.dead_letters` matching the `DeadLetter` DTO; this ADR does not add that table.

### D6 A — Recovery reconcile predicates

`reconcileTaskRecovery` requires `recovery.reconcile`, the current task recovery package, matching `expected_revision`, and task state `worker_lost`. The ended attempt has no live exclusive owner.

The Hub re-reads current authorized evidence. It does not trust a stale job claim, a former worker, or a superseded package revision.

| Observed condition | Package | Task | Error if the caller required availability |
| --- | --- | --- | --- |
| Completeness `complete`, no unsafe quarantine, no unknown external effect | `ready` | `available_for_recovery` | none |
| Completeness `partial` and project `allow_partial_recovery_restart` is true, restart from the verified base is safe, no unsafe quarantine, no unknown external effect | `ready` | `available_for_recovery` | none |
| Completeness `partial` and the policy flag is absent or false | `blocked` | `worker_lost` | `recovery_blocked` |
| Completeness `unknown`, missing required evidence, or unsafe resource quarantine | `blocked` | `worker_lost` | `recovery_blocked` |
| Any unfinished external operation with unknown outcome | `blocked` | `worker_lost` | `external_outcome_unknown` |

`allow_partial_recovery_restart` is an optional project boolean. Omitted or false means partial reclaim is refused. Only a human `owner` or designated project manager with `projects.manage` (and never an agent or service) may change `allow_partial_recovery_restart`; every change writes an audit record with the actor, prior/new value and optional reason (required when enabling on a restricted or critical project). A later additive migration adds nullable/default-false `aw.projects.allow_partial_recovery_restart` (see `DATABASE-SCHEMA.md`). `reconcileTaskRecovery` returns `404 not_found` for missing, archived or restricted-project tasks hidden from the caller. Stale recovery jobs may update a package only while their job claim UUID, ended attempt and expected package revision still match. They cannot overwrite a newer package, a replacement claim, or canonical task state.

A recovery claim remains `claimTask` from `available_for_recovery` with a new generation. Reconcile never restores the old generation.

### D11 A — Salvage quarantine and decision

`proposeSalvage` requires `recovery.salvage`. The caller is the former worker of the ended attempt and still has current ACL. The path `recovery_id` matches the body and the task's current recovery package. The referenced artifact version is currently readable by the proposer.

The write inserts an ACL-protected `salvage_proposals` row in `proposed`. It does not change the current checkpoint pointer, result, task state, lease, generation or replacement work. Reported Git metadata stays `reported`. Unverified or mismatched evidence stays quarantined.

`decideSalvage` requires `recovery.reconcile` by a designated human with task write and recovery policy. `expected_revision` matches the proposal. `expected_recovery_revision` matches the current package.

- `rejected` records the decision and leaves every salvage byte and Git observation quarantined. Canonical state is unchanged.
- `accepted` is allowed only when the proposed artifact version is integrity-verified and currently readable. Acceptance attaches that evidence to the recovery package as candidate recovery evidence under the current recovery revision. It does not apply a patch, rewrite a checkpoint, publish a result, restore the old generation, or mutate a live replacement attempt.
- Suspect, unverified, integrity-mismatched or inaccessible evidence cannot be accepted. The proposal stays quarantined and the call fails with `integrity_mismatch` or `invalid_reference`.

A stale salvage decision against a newer recovery revision is `revision_conflict`. Salvage never authorizes a canonical write from an expired generation.

### Agent controls — unsupported until verified

No harness or OS lifecycle row is verified. `crates/runner/src/process.rs` reports every process action as unsupported. Until a specific mode has observed evidence:

- `requestAgentControl` for `launch`, `pause`, `resume`, `stop` or `kill` returns `capability_unsupported` when the mechanism is known absent, or `capability_unavailable` when evidence is missing or expired.
- Hub never records `confirmed`, never signals a process, and never treats a scheduling hold, lease revoke, presence change or closed connection as process control.
- `listAgentControls`, `getAgentControl`, `requestAgentControl` and `reportAgentControl` stay scoped to the exact agent, session where established, Hub-issued `process_instance_id` and `command_generation`. A mismatched or superseded binding cannot change state.
- These four routes stay unmounted. Documenting `unsupported` does not authorize a fake success path.

This follows AGENTS.md invariant 5: unavailable capabilities are reported as `unsupported` or `unknown`.

### TBD-08 — proposed defaults for owner approval

These values copy the constants already used by the current Hub and persistence code, or the initial figures already written in the reliability contracts. They are **proposed defaults**, not approved production policy.

| Setting | Proposed default | Source |
| --- | --- | --- |
| Task lease TTL | 120 seconds | `crates/domain/src/task.rs` `LEASE_SECONDS`; `docs/05-reliability-security/CONCURRENCY-SPEC.md` |
| Absolute lease ceiling | 12 hours | `crates/domain/src/task.rs` `ABSOLUTE_LEASE_SECONDS` |
| Heartbeat target | 30 seconds | `CONCURRENCY-SPEC.md` initial test configuration |
| Missed-heartbeat presence timeout | 90 seconds | Proposed as three heartbeat targets (no code constant exists yet; pending owner sign-off). Presence stays independent of lease expiry. |
| Lease expiry scan | at least every 15 seconds | `CONCURRENCY-SPEC.md`; `crates/hub/src/maintenance.rs` `TICK_BUDGET` 10s + `TICK_PAUSE` 5s |
| Recovery / job claim TTL | 60 seconds | `RECOVERY-SPEC.md`; recovery job insert uses `max_attempts` 5 in `crates/persistence/src/task.rs` |
| Job retry | 5 attempts, exponential 1s to 60s, bounded jitter | `RECOVERY-SPEC.md`; `max_attempts` 5 |
| Manual DLQ redrive ceiling | at most 3 manual redrives per `dead_letter_id` before escalation | Proposed default; prevents indefinite operator retry loops |
| In-request DB retry | at most 3 attempts, about 100 ms, 400 ms, 1 s | `CONCURRENCY-SPEC.md` |
| Checkpoint target | 3 minutes, plus save on side effects, stages, result, handoff and stop | `RECOVERY-SPEC.md` |
| Checkpoint size | 256 KiB JSON and 64 evidence references | `RECOVERY-SPEC.md` |
| Dead-letter retention | 90 days after `resolved`; `dead` / `redrive_queued` retained until operator disposition (proposed escalation review at 30 days) | `STORAGE-RETENTION.md` (status split proposed for owner sign-off) |
| Security audit retention | 365 days | `STORAGE-RETENTION.md` |
| Replay / inbox pending retention | 30 days | `STORAGE-RETENTION.md` |

Owner approval is still required before TBD-08 can close.

## Alternatives

- Reuse `AuditRecordPage` for timeline and keep `request_id` required: forces fabricated request IDs for legacy and system rows.
- Fill missing `request_id` from `correlation_id`: conflates two identifiers and invents ingress identity.
- Let `events.read` imply `audit.read`: ordinary participants would see the security projection.
- Treat salvage acceptance as patch application: would let quarantined evidence overwrite canonical work.
- Mark unverified pause or kill as confirmed after a hold or revoke: fakes process control.
- Close TBD-08 from these copied constants without owner approval: the values remain test and contract initials.

## Compatibility and security

`listTimeline` is unmounted, so changing its response DTO does not break a production client. Making `AuditRecord.request_id` nullable is a disclosure of missing identity, not a grant. Timeline and audit stay separate permissions. Export uses the same authorized projection and is itself audited. Redrive cannot mint a new event identity or run two retries for one dead letter. Salvage and reconcile cannot revive an ended generation. Control routes continue to fail closed.

This ADR grants no process-control, integration-onboarding or HTTP MCP claim.

## Migration and rollback

No migration ships with this decision. A later implementation that mounts the eight unblocked routes must add nullable `audit_records.request_id`, persist the ingress UUID on new writes, add dead-letter storage matching `DeadLetter`, store `allow_partial_recovery_restart`, and keep salvage rows quarantined until an authorized decision. Rollback of that later work is a restore of the pre-migration backup. This docs change rolls back by reverting the contract commit.

## Acceptance

Independent review checks that the wire schemas, OpenAPI, permissions, recovery, state machines and this ADR state the same predicates. `python -B tests/stage0/check_contracts.py` must pass. Product mounts, migrations and runtime evidence remain `NOT_RUN` in this change.
