# AGENTS.md — Rules for All Coding Agents

This file is binding on all AI agents (Codex, Antigravity, subagents, and reviewers) working in the `Agent Workspace` repository at `D:\projects\ah`.

## 1. Project Purpose and Status

**Agent Workspace / Multi-Agent Coordination OS** is a vendor-neutral platform for coordinating people, AI agents, and subagents.

The English `AGENT-WORKSPACE-CONCEPT.md` (Revision 2) is the single source of truth for the product and architecture specification. `AGENT-WORKSPACE-CONCEPT.ru.md` is a non-normative Russian reference. `DECISION-LOG.md` records baseline decisions. `HANDOFF.md` contains current instructions for handing work between sessions.

## 2. Workspace Boundaries

- Work **exclusively** within `D:\projects\ah`.
- Reading, modifying, or referencing other local projects (including `D:\projects\nx`) requires the user's explicit permission to use them as references.
- Keep local development runtime files (`.ai/`, `MODEL-ROUTING*.md`, `.env`, and local secrets or logs) out of repository commits.

## 3. Technology Baseline from `DECISION-LOG.md`

- **Deployment** uses a self-hosted Team Hub (VPS / Tailscale) with local CLI / MCP / Runner on participants' machines.
- **Hub backend, CLI, MCP, and Runner** use Rust.
- **Human UI** uses React and TypeScript (web SPA).
- **Database and events** use PostgreSQL (ACID, transactional outbox, `LISTEN/NOTIFY`).
- **Artifacts** use a local content-addressed filesystem behind a storage abstraction that can support S3 in the future.
- **Transport** uses a REST JSON API (OpenAPI), SSE, local `aw mcp` (stdio), and an HTTP MCP endpoint.

> Specific crates, libraries, DDL, API endpoints, and wire schemas require Stage 0 completion and the corresponding ADRs or approved contracts.

## 4. Source-of-Truth Precedence

1. Current approved product requirements (`AGENT-WORKSPACE-CONCEPT.md`).
2. Approved decisions and ADRs (`DECISION-LOG.md`, followed by `docs/00-governance/` and `docs/02-architecture/ADR/`).
3. Approved domain contracts and specifications (`docs/03-contracts/`, `docs/04-integrations/`, `docs/05-reliability-security/`, and `docs/06-frontend/`).
4. Approved task packages (`docs/07-engineering/tasks/`).
5. The actual code and tests in the repository, which show what is implemented.

If documents conflict or a contract is missing, **stop the affected work and record the question or blocker**. Any choice of interpretation must be explicit.

## 5. Architectural Invariants

1. Hub operates fully deterministically with no required LLM calls.
2. Every agent and orchestrator is replaceable. Losing a process must preserve work state.
3. Agents cannot extend their own permissions or scope.
4. Every required operation goes through the shared domain layer and server-side permission checks. Keep business logic centralized across MCP, CLI, UI, and adapters. Client-side UI checks can only supplement server-side checks.
5. Report unavailable capabilities and telemetry as `unsupported` or `unknown`, without simulating them.
6. External LLM provider subscription OAuth tokens must stay out of Hub, including during transmission and storage. Reverse engineering private APIs to obtain quota information is prohibited.
7. Distinguish `advisory` coordination from `enforced` isolation. Promise physical restrictions on processes or filesystems only when a real enforcement mechanism exists.

## 6. Strict Engineering Rules from `AGENT-WORKSPACE-CONCEPT.md` §49

Violating any of these rules is grounds for rejecting a task or PR.

1. **Read before write.** Before making changes, consult the relevant approved documents, ADRs, task specification, actual file tree, and tests. Verify paths, symbols, endpoints, library versions, and external tool capabilities before relying on them.
2. **Evidence before claim.** Back every claim about an external API, SDK, quota, license, OSS code, or version with a primary source and a reproducible check. If access is unavailable, mark the claim `UNVERIFIED/BLOCKED`.
3. **Fact vs proposal.** Distinguish a verified fact, approved decision, proposal, example (EXAMPLE), and `TBD`.
4. **No silent design changes.** Make changes to architecture, contracts, data models, or the stack explicit. Escalate conflicts and unaccounted-for dependencies to the owner.
5. **No fake implementation.** Hard-coded demo values in production flows, empty stubs returning `200 OK`, fictitious telemetry, and suppressing errors to make tests pass are prohibited.
6. **No fake tests.** Report “tests passed” or “verified” only when the command actually ran and you observed its output. Give the exact command, status, and result. Mark unrun checks `NOT_RUN` and state why.
7. **No fake actions.** Claim a `commit`, `push`, `PR`, `deploy`, or migration only after confirming it actually happened.
8. **Minimal scope.** Modify only the files and modules authorized by the current task or task package.
9. **Check the edges.** Always check errors, concurrency, permissions, offline and reconnect behavior, stale data, idempotency, and `unknown outcomes`.
10. **Source provenance.** For any ideas or material taken from OSS, record the URL, commit or tag, path, verification date, verified license, and adaptation plan (§48).
11. **Review independently.** Implementers cannot approve their own work. Review the diff against the requirements in a fresh context.
12. **Report unfinished work.** Follow the reporting template and state what was done, which files changed, which tests ran, which did not run and why, and any blockers or limitations.
13. **Use safe operations.** Keep secrets, tokens, and private data out of logs. Destructive Git or database operations require explicit authorization.
14. **Update contracts deliberately.** Changing an approved contract requires an explicit change request or ADR and updates to every dependent schema and test.
15. **Verify real compatibility.** Add a client to the compatibility matrix only after running a real check against the specific version and mode.
