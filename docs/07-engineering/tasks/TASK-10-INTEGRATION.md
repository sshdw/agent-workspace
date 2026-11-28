# TASK-10-INTEGRATION — Cross-surface dogfooding and dual-harness validation

Status **Draft** · Owner **Participant 1 (integration lead)** · Revision **1** · 2026-11-28  
Stage **10** · [Registry](../TASK-REGISTRY.md) · [Test strategy](../TEST-STRATEGY.md) · [Acceptance matrix](../ACCEPTANCE-CRITERIA.md)

- **Requirements** — REQ-01, REQ-04–05, REQ-11, REQ-14, REQ-16 · [Concept §§6–8, 44–45](../../../AGENT-WORKSPACE-CONCEPT.md) · DEC-005/010 · E2E-01/21/23
- **Dependencies** — [TASK-09-HUMAN-UI](TASK-09-HUMAN-UI.md); [CLI spec](../../04-integrations/CLI-SPEC.md), [MCP tools](../../04-integrations/MCP-TOOLS.md), [agent integration](../../04-integrations/AGENT-INTEGRATION-SPEC.md), [capabilities](../../04-integrations/CAPABILITIES.md).
- **Objective** — Prove the same domain outcomes through REST, SSE, CLI, stdio MCP, HTTP MCP, and SPA with **two independently exercised client harnesses** on realistic workflows.
- **Scope** — End-to-end registration-to-result flows, inbox and event consumption, claim/result immutability, capability negotiation, Codex pilot path (non-production quota), second harness (e.g. Antigravity or approved alternate), integration test harness in `tests/pending` promotion.
- **Non-goals** — Declaring E2E-25 passed without OQ-007; skipping unknown capability reporting; Cloud Agents or vendor-specific shortcuts not in DEC-010.
- **Target files** — `tests/integration/**`, `tests/pending/cases.json` (promoted rows), `crates/hub/tests/integration_smoke.rs`, `crates/aw/tests/cli_mcp_parity.rs`, `.github/workflows/product-ci.yml` (integration job), `docs/07-engineering/integration-evidence/` (non-secret summaries).
- **Inputs / outputs** — Scripted scenarios aligning with [pending manifest](../../../tests/pending/cases.json); harness A and harness B logs with redacted tokens.
- **References** — [rmcp 3.12.0](https://crates.io/crates/rmcp/3.12.0) transport evidence in TECH-STACK; MCP schema [mcp-tools.schema.json](../../04-integrations/schemas/mcp-tools.schema.json).
- **Implementation plan** — Stand staging stack; automate E2E-01 minimum path; add parity matrix REST vs MCP vs CLI for core mutations; record two harness versions/OS; promote pending cases as they gain runtime.
- **Edge cases** — Cursor reconnect, duplicate client ids, partial MCP capability sets, CLI exit codes on unknown outcome, concurrent harness claims on disjoint tasks.
- **Tests** — `cargo test --test integration_smoke`, `npm run test:e2e` (subset), `python tests/pending/run_acceptance.py` with product gate enabled. Document `NOT_RUN` until stack exists.
- **Acceptance** — E2E-01 with two harnesses evidenced; E2E-21 multi-machine or multi-participant scenario; E2E-23 adapter/session lifecycle; quota scenarios respect OQ-007 blocker for production claims.
- **Review** — Cross-contract checklist: OpenAPI operations used match MCP tool mapping; permissions identical across transports.
- **Evidence** — Stage 0 MCP/HTTP/stderr fixtures only; full integration `NOT_RUN`.
- **Open questions** — OQ-009 Runner baseline for lifecycle portions of E2E-23.