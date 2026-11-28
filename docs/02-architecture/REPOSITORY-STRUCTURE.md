# Repository structure

- Status: proposed Stage 0 foundation
- Owner: Stage 0 architecture owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept §§41, 46–50](../../AGENT-WORKSPACE-CONCEPT.md)

| Path | Ownership and allowed imports |
| --- | --- |
| `docs/00-governance/` | Source index, requirements, decisions and change control. |
| `docs/01-product/` through `docs/08-operations/` | Product obligations, architecture, contracts, integrations, safety, UI, delivery and operations. |
| `verification/` | Isolated research PoCs only. Own dependency locks. No production crate or web app imports a verification target. |
| `tests/stage0/` | Executable contract and traceability checks without product targets. |
| `tests/pending/` | Stage 1+ behavioral specifications and fixtures. An explicit product gate promotes suites when their runtime exists. |
| `crates/domain/` | Planned shared kernel and domain module boundaries. No transport, UI, SQL or verification imports. |
| `crates/application/` | Planned authorized command/query orchestration and ports. Imports domain only. |
| `crates/persistence/` | Planned PostgreSQL and artifact-store adapters with typed mapping into application ports. |
| `crates/hub/` | Planned server composition, REST/SSE, HTTP MCP and job bootstrap. Imports application and adapters. |
| `crates/aw/` | Planned native CLI and stdio client bridge integrating Hub contracts, without owning server decisions. |
| `crates/runner/` | Planned optional local process/provider boundary and checkpoint delivery. No Hub database access. |
| `apps/web/` | Planned React/TypeScript SPA with generated transport types. |
| `deploy/` | Planned checked configuration and deployment files. Secrets and workstation state are ignored. |

The production paths are design locations only. Stage 0 creates no product targets. Engineering task packages state the owner and the exact relevant contract and acceptance gates. A later change to dependency direction needs a reviewed boundary decision. [Module boundaries](MODULE-BOUNDARIES.md)
