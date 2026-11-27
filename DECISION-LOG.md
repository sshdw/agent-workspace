# Decision Log — Agent Workspace

- Status `approved` (owner interview decisions before Stage 0)
- Date 2026-11-27
- Sole normative concept [AGENT-WORKSPACE-CONCEPT.md](AGENT-WORKSPACE-CONCEPT.md) (Revision 2, English)

> This root file is the authoritative record of decisions the owner made in the interview before Stage 0 in Codex. If the log later moves to `docs/00-governance/DECISION-LOG.md` as part of the documentation structure in §46, preserve all IDs and keep the decision content in one place. The root file may then hold a pointer to that location. Open `TBD` items and specific library or dependency choices require separate research and an ADR before they can be closed.

---

## Approved Decisions (Owner Interview — 2026-11-27)

### DEC-001 — First-Release Deployment Topology (`TBD-03` baseline)
- **Status** — `approved` (high-level direction, with installation, runbook, and threat model details to be defined in Stage 0)
- **Decision** — The first production release uses a **Self-hosted Team Hub** (Docker or a server process on one VPS or in the team's Tailscale network), with **local CLI, MCP, and Runner** components on participants' machines.
- **Rejected alternatives** — Multi-tenant cloud SaaS from the first release, or a local-first deployment on one developer's machine using a tunnel or Git sync.
- **Consequences** — The data model retains `workspace_id` for isolation and future expansion. The first release's infrastructure serves a self-hosted team without SaaS billing.

### DEC-002 — First Production Release Scope (`TBD-15` scope policy)
- **Status** — `approved`
- **Decision** — Deliver the full mandatory scope in §44 of `AGENT-WORKSPACE-CONCEPT.md` in v1.0, including Usage/Quota Management with a verified provider source and the Human UI, even if this extends Stages 0–10.
- **Rejected alternative** — An interim release that defers quotas, the UI, or some Knowledge types to v1.1.
- **Consequences** — The team can start dogfooding as vertical slices become available (§45). The final v1.0 release gate still includes all of §44, including E2E-01..E25.

### DEC-003 — Pilot Clients and Stage 0 Quota PoC Priority (`TBD-06` target)
- **Status** — `approved` (target direction, with actual quota support to be verified in Stage 0)
- **Decision** — Use two independent harnesses, **Codex and Antigravity**, as the pilot pairing for E2E-01 and dogfooding. Also support general-purpose MCP and CLI clients for any custom agent. Stage 0 must investigate official or documented quota telemetry sources without reverse engineering or bypassing safeguards (§33).
- **Consequences** — Support for specific windows (five-hour and weekly) in Codex, Antigravity, and other providers remains `RESEARCH REQUIRED` until the Stage 0 Quota PoC is complete.

### DEC-004 — Human UI Form Factor (`TBD-12` baseline)
- **Status** — `approved` (design system, screens, and UX specification to be defined in Stage 0)
- **Decision** — The first Human UI is a **web application (SPA)** served over HTTPS by the Hub or alongside it. Participants can access it from any OS without installing a separate desktop client.
- **Rejected alternatives** — A separate desktop application (Tauri or Electron) in v1.0, or a mandatory terminal UI in v1.0.

### DEC-005 — Local Integration Through CLI, MCP, and an Optional Local Runner (`TBD-07` baseline)
- **Status** — `approved` (contracts, capabilities, and platform boundaries to be defined in Stage 0)
- **Decision** — Provide a unified cross-platform **CLI, MCP over stdio, and lightweight optional Local Runner**.
  - The Local Runner must support automatic heartbeats, saving checkpoints and Git patches, reconnecting, collecting available telemetry, and managing the lifecycle of supported CLI processes.
  - Agents must also be able to connect **without a Runner**, directly through API, MCP, or CLI.
  - Full OS sandboxing and mandatory containerization are outside the v1.0 scope.
  - Distinguish `advisory` scope from `enforced` scope. Clients may declare `scope.enforce` only when they have a verified enforcement mechanism.
  - The architecture must allow a full `Managed Runner` with isolation and enforcement to be added later without rewriting the core.

### DEC-006 — Baseline Technology Stack (`TBD-01` language/runtime level)
- **Status** — `approved` (languages and components, with specific crates, libraries, versions, and package managers to be selected and verified by Codex in Stage 0)
- **Decision**
  - Use **Rust** for the **Hub backend, CLI, MCP server, and Local Runner**, with unified native binaries for Windows, Linux, and macOS and a server binary or container for the Hub.
  - Use **React + TypeScript** for the **Human UI (Web SPA)**.
- **Rejected alternatives** — Full-stack TypeScript (Node.js or Bun), Go + React/TS, and Python + React/TS.

### DEC-007 — Data, Artifact, and Event Storage (`TBD-02` baseline)
- **Status** — `approved` (core technologies, with DDL, the exact outbox schema, and the S3 adapter to be defined in Stage 0)
- **Decision**
  - Use **PostgreSQL** for the **primary database and transactional outbox**, with ACID transactions, atomic claims, leases and fencing, background jobs, and `LISTEN/NOTIFY` to speed delivery from the durable outbox.
  - Use the **local filesystem (Local FS)** for **artifacts**, with a content-addressed layout and integrity checks, behind a storage abstraction that can support an S3-compatible backend in the future.
- **Rejected alternatives** — SQLite, or a separate event broker (Redis/NATS) and mandatory MinIO/S3 in v1.0.

### DEC-008 — Authentication for Humans and Agents (`TBD-04` baseline)
- **Status** — `approved` (detailed role matrix, CSRF and cookie policy, and threat model to be defined in Stage 0)
- **Decision**
  - Give people built-in Hub accounts with invite-based registration, `HttpOnly` web sessions, and optional OIDC or GitHub OAuth.
  - Give the CLI, Runner, and agents separate **scoped API tokens**. Store token hashes in the database, support immediate revocation, and bind tokens to a human owner or service identity and to scopes. External LLM provider subscription OAuth tokens must stay outside the Hub, with transmission to the Hub and storage in it prohibited (§5, §33).

### DEC-009 — Git Integration Model (`TBD-09` baseline)
- **Status** — `approved` (path normalization, worktree commands, and GitHub/GitLab API details to be defined in Stage 0)
- **Decision** — The Hub must not store server-side Git clones of the source code (§3, §22).
  - The local CLI or Runner on the participant's machine provides Git metadata (branch, commit SHA, working tree or dirty files), generates recovery patches, and manages local `git worktree` instances when the repository and required permissions are available.
  - An optional **GitHub/GitLab API or webhook connector** verifies PR, CI, and merge status on the remote host. When someone adds a link manually without confirmation from the external system, mark its status `unverified` or `reported`.

### DEC-010 — Transport and API Contracts (`TBD-05` baseline)
- **Status** — `approved` (exact wire schemas, OpenAPI, MCP tools, and CLI subcommands to be defined in Stage 0)
- **Decision**
  - The **primary machine and UI API** is a versioned **REST JSON API** with a machine-readable specification (OpenAPI).
  - **Real-time updates and event delivery** use **SSE**, with replay by cursor or `Last-Event-ID` over a durable transactional outbox.
  - **MCP** uses a local `aw mcp` stdio bridge to the Hub for IDE and CLI clients, plus an HTTP MCP endpoint in the Hub for compatible remote clients.

### DEC-011 — Default Policy for Resource Locks and Review Gates (`TBD-09` / `TBD-11` baseline)
- **Status** — `approved` (exact path overlap rules and policy matrix to be defined in Stage 0)
- **Decision** — Use a hybrid default.
  - **Resource Locks (§15)** — Block overlapping `resource paths` in the same worktree/branch unless an authorized actor explicitly overrides the block and records the reason in the audit log. For different worktrees, issue a warning and record the risk of logical or merge conflicts while allowing work to proceed in parallel isolation.
  - **Review Gates (§21)** — Configure the review policy per project or task. The policy may allow agent or automated review for routine or minor changes. Critical changes and architecture decisions require human approval.

---

## Open Items (`TBD` for Stage 0 in Codex)

These items remain open until the corresponding Stage 0 research and contracts are complete.

- **TBD-01 (Part 2)** — Specific Rust crates (web framework, DB driver/ORM, MCP SDK, CLI parser, async/TLS), frontend libraries, and exact toolchain and package manager versions.
- **TBD-02 (Part 2)** — Exact database schema, migration mechanism, outbox and DLQ retention, and content-addressed filesystem layout details.
- **TBD-03 (Part 2)** — Specific Docker and deployment layout, TLS and reverse proxy configuration, and separation of dev, test, staging, and prod environments.
- **TBD-04 (Part 2)** — Exact matrix of permissions and roles, token TTLs, rotation and revocation, and CSRF and rate limit policy (`PERMISSIONS.md`, `THREAT-MODEL.md`).
- **TBD-05 (Part 2)** — Specific REST endpoints, error envelope, OpenAPI schema, set of MCP tools, CLI commands, and event envelope schema.
- **TBD-06** — Verify official quota telemetry sources in practice, prioritizing Codex and Antigravity, and define the specification in `USAGE-QUOTA-SPEC.md`.
- **TBD-07 (Part 2)** — Exact set of capability IDs, protocol between the Local Runner and Hub, and supported lifecycle modes by OS (Windows, Linux, and macOS).
- **TBD-08** — Exact values for lease TTL, heartbeat interval, checkpoint frequency and size limits, retry and backoff, and DLQ retention.
- **TBD-09 (Part 2)** — Path normalization, globs, and case sensitivity for Windows, Linux, and macOS, plus the exact worktree workflow and GitHub/GitLab API contract.
- **TBD-10** — Default quota alert thresholds, budget rules, and rules for the deterministic quota-aware scheduler.
- **TBD-11** — Exact state machine for Knowledge and Decision statuses, and policy for context budgets and truncation.
- **TBD-12 (Part 2)** — Design system, screen information architecture, and UX states for the Web SPA.
- **TBD-13** — Research OSS reference implementations with pinned URLs, commits, and licenses, and choose the project's own license.
- **TBD-14** — Target SLOs, RPO/RTO, and retention and privacy policies.
- **TBD-15 (Part 2)** — Final list of optional features and SDK languages outside the mandatory v1.0 scope.
