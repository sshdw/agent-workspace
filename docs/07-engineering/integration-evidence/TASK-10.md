# TASK-10 | Single-host integration evidence

**Historical boundary — not candidate evidence.** This record is bound to PR #17 baseline `dadf9d37e8187d1bf2bc45fcd94eeeac21b8c0c9`; observations must not be carried forward as evidence for a later candidate without a fresh authorized run.

**2026-12-16 · Engineering diagnostic, not acceptance.** Product baseline: draft PR #17,
`dadf9d37e8187d1bf2bc45fcd94eeeac21b8c0c9`. Use the PR head containing these tests
for reproduction. No product, CI, transport or pending-manifest changes.

## Reproduce from the repository root

Use a non-root, private development environment with loopback available. Tested on Debian
13, Python 3.12.16, Rust/Cargo 1.97.1, PostgreSQL 18.7 (`postgres`, `initdb`, `pg_ctl`,
`createdb` on PATH). The optional browser probe used Node 24.16.0, npm 11.13.0,
Playwright Python 1.62.0 and Chromium headless shell 156.0.8078.79 at 1440 × 960.

```sh
python3 -B tests/integration/run.py

# Optional browser probe: use a private virtualenv and a trusted Chromium executable.
python3 -m pip install playwright==1.62.0
(cd apps/web && npm ci --engine-strict --no-audit --no-fund --ignore-scripts && npm test)
python3 -B tests/integration/run.py --spa --chromium "$(command -v chromium-headless-shell)"

# Inventory only: no real-product driver is supplied.
python3 -B tests/pending/run_acceptance.py --case E2E-01 --case E2E-21 --case E2E-23
```

The launcher builds `aw`, runs `cargo test --locked --test cli_mcp_parity`, starts a fresh
loopback-only PostgreSQL cluster and runs `cargo test --locked --test integration_smoke -- --include-ignored --nocapture`. The test migrates an isolated database, starts a
default Hub with a separate runtime role and creates two temporary accounts in one
synthetic restricted project. This is **not** a checkout of a pilot Git project.
Do not supply real credentials or run the ignored test against an existing service.
The launcher stops the cluster and discards private state. Keep raw logs private.
With `--spa`, Vite serves the built app against that same Hub, not a mock.

## Observations

Both launcher modes passed 2 CLI and 2 Hub tests locally. A zero exit validates
the checked invariants, **not** unavailable features. Ordinary workspace tests skip
the database scenario; existing Product CI does not run this launcher.

Negotiation returned `unsupported` and not permitted for `lifecycle.stop` and
`events.receive`. For the existing test probe `provider.quota.live`, it returned
`unknown`, not permitted, with OQ-007 in the reason. This is a fixture observation,
not an approved production capability or proof of provider quota access.

| Surface | Observed on this build |
| --- | --- |
| REST | Owner bootstrap, invitation acceptance, agent registration, two distinct sessions and scoped negotiation succeeded. Restricted task returned 404 before a read grant. Read-only claim returned 403 without changing state. Inbox GET returned 404. |
| CLI + REST | Same capabilities, context and authorized result. Read-only claim exited 3 with the same denial. CLI claim, REST start and CLI result replayed through the other surface. Database: one attempt, one result and one publication event. Disconnected negotiation exited 5, not a permission decision. |
| Events / SSE | A snapshot cursor replayed the same event IDs and resumed without duplicates. Even with `Accept: text/event-stream`, the response was JSON bounded polling with `live=false`, not SSE. |
| stdio / HTTP MCP | `aw mcp` exited 6, no protocol stdout. Authenticated POST to default `/mcp` returned 404. The debug-only HTTP fixture is not a product transport. No MCP parity claim. |
| SPA | Sign-in, workspace selection, task title and task/context GETs worked. Task list and reviews GETs returned 405. Full task details and browser workflow remain blocked. No npm `test:e2e` script exists. |

## [Acceptance](../ACCEPTANCE-CRITERIA.md) gates

All three cases remain **NOT_RUN** in the inventory. Participant 1 owns acceptance;
TASK-09 is not yet accepted. A green build or two local sessions do not close these gates.

- **E2E-01 · BLOCKED:** need two authorized people on different machines, one approved
  existing Git project, and independently exercised Codex and Antigravity (or an
  explicitly approved alternative). Record OS, version, mode, communication,
  permitted readback and denied action per client. No live quota claim (OQ-007).
- **E2E-21 · BLOCKED:** need the human and direct-worker workflow, including
  communication, recovery and review, with every AI orchestrator off and model access
  verifiably denied. A model-free script and unavailable inbox do not establish that.
- **E2E-23 · BLOCKED:** need a real supported adapter, agreed lifecycle controls
  (OQ-009), authorized failure/disable/restore and degraded-state observations while
  other direct and peer clients retain shared work. Negotiation reported lifecycle
  stop unsupported. A disconnected CLI check is not adapter recovery.
