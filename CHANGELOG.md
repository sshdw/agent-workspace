# Changelog

## Unreleased · Development only

- Security fix: removing a member now also revokes the live tokens of every agent they own, child agents included, and a bearer token authenticates only while the human behind it, for an agent its owner, is an enabled account and an active member. Tokens of a removed member's agents get `401 invalid_credential` instead of `403 permission_denied`. Tokens of a disabled account and of its agents are refused the same way on every operation, including task writes, workspace reads and `openAgentSession`, where they were still accepted. `openAgentSession` now checks the offered `versions` like `negotiateClient`: `406 version_unsupported` when `1.0` is not among them, `400 invalid_request` when they are missing or malformed. Revoking a credential or removing a member still does not release the leases or record the end of the sessions bound to the revoked tokens.
- Security fix: credential issue, rotation and revocation, invitation issue and revocation, member revocation, project and workspace creation, workspace edits and agent registration now check the caller again under the locks taken for the write. A request that was still waiting when its session or token was revoked, its account disabled, or its member removed or demoted is refused with the usual `401`, `404` or `403` and changes nothing; one that commits first stands. These workspace operations also refuse a live token of a disabled account with `401 invalid_credential`. `openAgentSession` now requires the declared `agents.session` scope and an owner who is still an active owner, admin or member of the workspace, otherwise it returns `403 permission_denied`; reissue agent credentials that open sessions without that scope. Fresh password verification for credential management is still not enforced.
- Security fix: `registerChildAgent` now requires the parent to belong to the caller and to be active, enabled and unexpired; any other parent gets `404 not_found`. A child is registered with a lifetime of 24 hours, or until the parent's lifetime ends if that is sooner, and the limits of 50 active and 100 registered descendants now count from the root agent. A child stops counting towards the limits of 10 active direct children and 50 active descendants once its lifetime has ended or it is disabled; it still counts as registered. An agent bearer is refused with `401 invalid_credential` on task, event, quota, knowledge, artifact, Git and review operations and on `openAgentSession` once the agent is not active or its lifetime has ended, or once an ancestor is disabled, expired or has another owner. In those cases credential issue returns `404 not_found`, and so does rotation of a credential that has not expired itself; otherwise both shorten `expires_at` to the agent's lifetime. Because credentials now end with the agent, rotating one after the agent's lifetime has ended normally returns `409 invalid_transition`, as for any expired credential. Children registered earlier are held to 24 hours from registration, so expect older ones to stop working. Stopping a parent does not stop its existing children. A child's scopes are still not compared with those of its parent. `listWorkspaces` does not apply these agent checks yet.
- Security fix: `grantProjectAccess` and `revokeProjectGrant` now require a workspace owner, or an admin holding their own live, direct `projects.manage` grant on that project. The admin role alone no longer manages any project, and such callers get the same `404 not_found` for existing and unknown projects and grants. Only an owner can issue or revoke a grant that carries `projects.manage` or belongs to an owner or admin. A grant issued by a designated admin inherits the expiry of that admin's designation only when the designation has one, and no API operation can set one yet. Revoking the designation, or demoting or removing the admin, does not revoke grants they already issued; an owner must revoke those separately. Project creators keep managing their projects. Grants issued earlier stay valid, so review existing `projects.manage` grants held by admins.
- Security fix: `inviteMember` now requires a human web session, as the contract declares, and refuses every bearer token with `403 permission_denied`. `acceptInvitation` now requires the issuer to still be an active member who may issue that invitation. Pending invitations from a removed, demoted or disabled issuer fail with the same `401 invalid_credential` as an expired or revoked invitation.
- Behavior change: the Hub now returns `400 invalid_request` for authority it would previously have dropped silently. Credential issue, project grants, `registerAgent` and `registerChildAgent` refuse `project_ids`, `task_ids`, `resource_prefixes`, undeclared fields and scopes outside the contract constraints; credential rotation refuses undeclared fields. Both registration operations also refuse `lifetime_expires_at` and non-empty `authority.scopes`, because the Hub does not store them yet. Send `scopes: []` when registering an agent and bound its access through credentials and project grants.
- Task event polling also recovers with a fresh snapshot and bounded backoff after `400 cursor_invalid` or `410 snapshot_expired` on poll and snapshot reads.
- Task event polling refreshes the authorized snapshot and resumes from its cursor after `410 cursor_expired` or `409 scope_changed`. Recovery clears stale event sync state and paces retries after failures.
- Fixed OpenAPI type generation on Windows by invoking the installed CLI with Node.
- At historical development baseline `ff90866fa7fe2837b352e0c2602afeee7d3ad10d` (2026-12-24), the added `getProject`, `listRepositories` and `listTaskResults` routes provide scoped reads. Repository listing requires project and Git read permissions; task result listing omits artifact, Git and evidence details and masks the author.
- Linux Product CI runs static route and HTTP MCP fixture-target checks, including a guard for undocumented production routes. At that baseline the inventory recorded 176 operations, 103 explicit production routes, 73 missing routes and six fixture bindings with REST targets; strict parity fails on the known gaps. These checks do not establish runtime behavior or full MCP catalog parity.
- The format-1 acceptance driver scaffold has an empty handler registry. The baseline inventory reported 31 cases `NOT_RUN`; it is not product acceptance. The optional same-Hub browser diagnostic includes a narrow task-list keyboard smoke, not accessibility or visual acceptance.
- PR #32 was an unmerged draft at that historical cutoff. No release tag, signature or distribution approval is implied by these development entries.
- Added a local Linux x86-64 build, integrity check and private evidence index for the [TASK-12 draft](deploy/release/README.md). The package version (0.1.0) is distinct from the REST wire version (1.0). No release tag, signature or distribution approval.
- The single-host TASK-10 runner exercises a shared Hub. Its SPA checks now require the seeded task and review through the authorized collection reads. This is not two-machine acceptance. Events still use bounded JSON polling; public SSE, production HTTP MCP and stdio MCP are unavailable. Runner process control remains unsupported.
- **OQ-007 remains open.** Antigravity CLI 1.5.19 exposed both windows in the earlier isolated probe only. Product Antigravity and Claude Code quota telemetry are NOT_RUN. Codex App Server telemetry is non-production. Neither fixture data nor probe results satisfy E2E-25. See [provider evidence](docs/04-integrations/PROVIDER-COMPATIBILITY.md).
- Production validation, rollback and restore, dependency notices, mandatory acceptance evidence and independent human approval remain outstanding.

## Stage 9

- TASK-09 adds the Human UI SPA under `apps/web` with SCREENS.md routes, cookie session and CSRF client wiring, snapshot plus bounded `streamEvents` polling (no browser SSE), reported versus verified Git labels, and an honest OQ-007 usage limitation banner. `npm run typecheck`, `npm test`, and `npm run build` in `apps/web` pass on this host (Node 26; engines still pin Node 24.16.0). Browser visual QA and E2E-16/22 are NOT_RUN.

## Stage 8

- TASK-08 records reported and verified Git links, review gates bound to the current result, and external reconciliation that stays unknown until the caller supplies authorized evidence. `aw.git_links` has no revision column, so those links stay at revision 1 and any other expected revision is rejected. Provider connectors, host attestation, and a Hub checkout are not implemented. E2E-10/18 product path is covered by the fixture integration; live provider and cross-host evidence are NOT_RUN.

## Stage 7

- TASK-07 adds quota observations, budgets, alerts, and claim blocking on confirmed fresh exhaustion. Live provider telemetry and E2E-25 stay blocked on OQ-007. [PR #11](https://github.com/sshdw/agent-workspace/pull/11)

## Stage 6

- TASK-06 adds append-only knowledge versions and confined artifact publication with digest checks and path-escape rejection. [PR #10](https://github.com/sshdw/agent-workspace/pull/10)

## Stage 5

- TASK-05 adds lease renewal, checkpoints, and blocked recovery packages in the claim transaction, with a bounded event poll and an unsupported runner process report. [PR #9](https://github.com/sshdw/agent-workspace/pull/9)

## Stage 4

- TASK-04 adds dependency replacement, deterministic readiness, holds, and advisory resource locks inside the claim transaction, including audited human overrides. [PR #8](https://github.com/sshdw/agent-workspace/pull/8)

## Stage 3

- TASK-03 adds the shared task claim, lease, and immutable result path used by REST and the aw CLI, with idempotent receipts, audit, and outbox. [PR #7](https://github.com/sshdw/agent-workspace/pull/7)

## Stage 2

- TASK-02 adds workspace identity, web sessions, scoped credentials, membership and project grants, agent registry lineage, and server-side revocation. [PR #6](https://github.com/sshdw/agent-workspace/pull/6)

## Stage 1

- TASK-01 adds the pinned Rust workspace, a forward-only PostgreSQL migration command, Hub liveness and readiness, bounded credential primitives, and product CI with a native platform matrix and disposable PostgreSQL integration.

## Stage 0

- Wave 0 established the English normative concept and non-normative Russian reference, development preflight and governance audit. [Initial reviewed canon](https://github.com/sshdw/agent-workspace/commit/eed3b62de398af44aaa68e410bdc7da37a06b51c)
- Wave 1 published the project license, pinned OSS research and isolated dependency, provider and PostgreSQL evidence. [Wave 1 review](https://github.com/sshdw/agent-workspace/pull/1)
- Wave 2 published the architecture, wire, persistence and security foundation. The posted commit passed the Stage 0 document validation and disposable PostgreSQL 18.7 schema smoke. [Wave 2 review](https://github.com/sshdw/agent-workspace/pull/2) · [CI evidence](https://github.com/sshdw/agent-workspace/actions/runs/46159733108)
- Wave 3–5 (readiness branch, [PR #3](https://github.com/sshdw/agent-workspace/pull/3)) adds integration and frontend contracts, engineering task packages `TASK-01`–`TASK-12`, operations docs under `docs/08-operations/`, pending acceptance manifest, and Stage 0 executable extensions.
- Stage 0 closes with live Antigravity CLI **1.5.19** quota probe (`agy -p "/usage"`, both Five Hour and Weekly rows observed). OQ-007 remains open for Hub adapter, E2E-25, and production release; Claude Code telemetry still `NOT_RUN`.
