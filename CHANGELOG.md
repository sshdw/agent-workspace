# Changelog

## Unreleased · Development only

- Fixed OpenAPI type generation on Windows by invoking the installed CLI with Node.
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
