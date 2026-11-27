# HANDOFF.md — Stage 0 Handoff to Codex

The 2026-11-27 handoff follows a concept review and an architecture interview with the owner (`/grill-me`). The working repository is `D:\projects\ah`. **Codex** executes Stage 0 under `MODEL-ROUTING-AGENT.md` and `AGENTS.md`.

---

## 1. Current State of `D:\projects\ah`

The repository is in Stage 0 (Research & Contracts). Product implementation has yet to begin and requires owner approval of the mandatory Stage 0 contracts.

- `AGENT-WORKSPACE-CONCEPT.md` is the English product and architecture specification (Revision 2) and the sole normative concept. `AGENT-WORKSPACE-CONCEPT.ru.md` is a non-normative Russian reference.
- `DECISION-LOG.md` is the authoritative log of owner decisions from the initial interview (`DEC-001` through `DEC-011`).
- `AGENTS.md` sets the rules for all coding agents.
- `MODEL-ROUTING-AGENT.md` is the local Codex runtime guide adapted for Agent Workspace.
- `MODEL-ROUTING-ANTIGRAVITY-AGENT.md` is the corresponding local-only runtime guide for Google Antigravity.
- `HANDOFF.md` is this handoff.

Wave 0 records its environment evidence and concept audit in [STAGE-0-PREFLIGHT.md](docs/00-governance/STAGE-0-PREFLIGHT.md) and [OPEN-QUESTIONS.md](docs/00-governance/OPEN-QUESTIONS.md). Publication of the Wave 0 baseline requires independent review. Research, design, and documentation for the remaining `docs/` structure (§46), specific dependencies, database schema, API, UI/UX, and task plan are Stage 0 work.

---

## 2. Index of Approved Owner Decisions

The authoritative wording and prerequisites are in the root [DECISION-LOG.md](DECISION-LOG.md). Use this index to find the relevant decision.

1. `DEC-001` — Self-hosted Team Hub and local team tools for the first release.
2. `DEC-002` — Full v1.0 scope, including Usage & Quota, Human UI, and the §44 release gates (E2E-01 through E2E-25).
3. `DEC-003` — Codex and Antigravity pilots, generic MCP/CLI clients, and the required quota PoC.
4. `DEC-004` — First-release web SPA and HTTPS delivery.
5. `DEC-005` — CLI/MCP and optional Local Runner, runnerless access, process capabilities, and scope enforcement boundaries.
6. `DEC-006` — Hub and local tool stack, and web frontend stack.
7. `DEC-007` — PostgreSQL, durable events, and content-addressed artifact storage.
8. `DEC-008` — Human accounts, scoped agent credentials, and provider subscription-token boundaries.
9. `DEC-009` — Local Git operations and verification of hosted PR, CI, and merge status.
10. `DEC-010` — REST/OpenAPI, SSE replay, and stdio and HTTP MCP.
11. `DEC-011` — Default rules for resource overlap, audited overrides, and review approval.

---

## 3. Stage 0 Work for Codex (Research & Contracts)

Follow `AGENT-WORKSPACE-CONCEPT.md` §§46–52 and `AGENTS.md`. Base claims on evidence and keep code within the authorized Stage 0 scope.

1. **Establish the documentation structure (`/docs/`).**
   - Build the structure required by §46. Create each document as its substantive content becomes available.
   - Index the root decision log from `docs/00-governance/DECISION-LOG.md`, or move the canonical log there and leave a pointer at the root. Set up `DOC-INDEX.md`, `OPEN-QUESTIONS.md`, `REQUIREMENT-TRACEABILITY.md`, and `CHANGE-CONTROL.md`, carrying forward the existing open-questions draft.
2. **Run the required Quota & Integration Proof of Concept (`TBD-06`, `TBD-07`, §8, §35).**
   - Use official documentation and real available environments to investigate permitted usage/quota telemetry sources and lifecycle, MCP, and hook capabilities for **Codex**, **Antigravity**, and baseline open clients. Keep the research within documented and permitted access, without reverse engineering or violating terms of service.
   - Record results in `docs/04-integrations/PROVIDER-COMPATIBILITY.md` and `USAGE-QUOTA-SPEC.md`. If a confirmed source for the five-hour or weekly window is missing, explicitly record the limitation or release blocker under §35 and agree on its disposition with the owner.
3. **Research OSS reference implementations (`TBD-13`, §48).**
   - Find and verify relevant OSS projects for Rust MCP SDKs, outbox and lease patterns, task coordination and worktree tooling, authentication, and UI primitives.
   - In `docs/04-integrations/REFERENCE-IMPLEMENTATIONS.md`, record each project's exact URL, commit or tag, paths, verification date, actual license from LICENSE/NOTICE, and applicability. Select a license for Agent Workspace and obtain owner approval.
4. **Select specific dependencies and prepare architecture ADRs (`TBD-01`, `TBD-02`, `TBD-03`).**
   - Select and verify compatible Rust crates for web/HTTP, SQLx/migrations, OpenAPI, MCP, SSE, CLI, and Argon2/auth, and React/TypeScript dependencies for routing, state/query, UI, and OpenAPI generation and client use.
   - Prepare `TECH-STACK.md`, `SYSTEM-ARCHITECTURE.md`, `MODULE-BOUNDARIES.md`, and `REPOSITORY-STRUCTURE.md`. Build a runnable spike if needed, keeping it a separate PoC until product code is approved.
5. **Design domain and security contracts (`TBD-04`, `TBD-05`, `TBD-08` through `TBD-12`, `TBD-14`).**
   - Under `docs/03-contracts/`, prepare `DATA-MODEL.md`, `DATABASE-SCHEMA.md`, `API-SPEC.md` with OpenAPI, `EVENT-SCHEMA.md`, `STATE-MACHINES.md` (exact task, lease, review, and Knowledge transitions), `ERROR-CONTRACT.md`, and `VERSIONING-COMPATIBILITY.md`.
   - Under `docs/04-integrations/`, prepare `AGENT-INTEGRATION-SPEC.md`, `CAPABILITIES.md`, `MCP-TOOLS.md`, `CLI-SPEC.md`, `ADAPTER-SDK.md`, and `GIT-INTEGRATION.md`.
   - Under `docs/05-reliability-security/`, prepare `THREAT-MODEL.md`, `PERMISSIONS.md` (role and ACL matrix), `CONCURRENCY-SPEC.md` (fencing, idempotency, outbox), `RECOVERY-SPEC.md`, `STORAGE-RETENTION.md`, `BACKUP-RESTORE.md`, and `PRIVACY-TELEMETRY.md`.
   - Under `docs/06-frontend/`, prepare `UI-UX-SPEC.md`, `SCREENS.md`, `INTERACTION-STATES.md`, and `DESIGN-SYSTEM.md`.
6. **Prepare the engineering plan and task packages (`docs/07-engineering/`).**
   - Prepare `IMPLEMENTATION-ROADMAP.md`, `TASK-REGISTRY.md`, `TEST-STRATEGY.md`, `ACCEPTANCE-CRITERIA.md` (traceable to E2E-01 through E2E-25), `REVIEW-GATES.md`, and the first `ready` task packages under `tasks/` using the §47 template.
   - Update §6 in both local routing guides, `MODEL-ROUTING-AGENT.md` and `MODEL-ROUTING-ANTIGRAVITY-AGENT.md`, with the actual smart gate script, CI checks, and exact `Stage/PR -> Class` mapping.

For TBD-02, the owner approved an isolated PostgreSQL service container on Ubuntu GitHub Actions, limited to executable Stage 0 contract and CI checks and verification PoCs. Select the exact server version and image digest during stack research. The `STAGE-0-PREFLIGHT.md` draft records the verification scope and evidence requirements.

---

## 4. Constraints for Codex at Startup

- Product implementation (`Stage 1+`) requires the owner's approval of the Stage 0 baseline contracts.
- Close remaining `TBD` items only with a verified ADR or source, or raise an explicit question with the owner in Russian using the format in `MODEL-ROUTING-AGENT.md` §1.
- Work strictly in `D:\projects\ah`. Accessing `D:\projects\nx` or copying code or project-specific rules from it is prohibited.
