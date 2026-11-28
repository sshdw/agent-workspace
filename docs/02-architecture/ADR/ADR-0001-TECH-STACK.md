# ADR-0001 — Technology stack

- Status **Approved**
- Date 2026-11-27
- Decision owner Agent Workspace owner
- Addresses TBD-01 and supplies dependency evidence for TBD-02 through TBD-05
- Sources [Concept §§41–43, 48–50 and 52](../../../AGENT-WORKSPACE-CONCEPT.md), [decision log](../../../DECISION-LOG.md), [technology stack and evidence](../TECH-STACK.md), [runnable spike](../../../verification/tech-stack/README.md)

## Context

The owner approved Rust for the Hub and native local tools, React and TypeScript for the browser SPA, PostgreSQL and local content-addressed files for persistence, and REST/OpenAPI, SSE, and two MCP transports for access. Stage 0 needs a coherent dependency baseline that can be reproduced and kept behind the existing domain boundaries.

## Decision

Adopt the exact dependency, toolchain, and feature selections in [TECH-STACK.md](../TECH-STACK.md) as the Stage 1 starting baseline. Use Tokio and Axum at the Hub edge, SQLx with PostgreSQL and versioned SQL migrations, Utoipa for OpenAPI schema tooling, rmcp for MCP, Clap for CLI arguments, and an explicit Ring-backed rustls setup for outbound Rust HTTPS. Use the approved authentication flows with the reviewed credential primitives.

Build the browser SPA with React, TypeScript, npm, and Vite. Use React Router, TanStack Query, React Flow, and the generated OpenAPI types with openapi-fetch. The Hub authenticates and authorizes operations. The graph component and caches are presentation and client-state tools.

Use the pinned PostgreSQL 18.7 Bookworm index for the isolated Stage 0 service job. Use the [recorded hosted run](../TECH-STACK.md#postgresql-and-deployment-evidence) as compatibility evidence for the isolated fixture. Deployment details, supported MCP clients and protocol policy, auth parameters, and exact schema and migration contracts remain governed by their own decisions.

## Alternatives considered

| Option | Disposition |
| --- | --- |
| Adopt the upstream default feature sets for all Rust packages | Prefer the tested feature sets to control which database families and TLS providers enter the normal build. |
| Move the SPA to TypeScript 7.0.2 in this baseline | Defer until the chosen generator declares support and the strict install, generation, type-check, and runtime tests pass together. |
| Handwrite the browser API types | Prefer generation from the versioned API document to reduce drift. Keep a runtime client check against a real server. |

## Consequences

- Pin toolchains and lockfile resolutions and repeat the relevant checks when updating dependencies. Verify distribution terms and notices for the resolved graph before release.
- Use the observed Windows compatibility results to inform implementation. Confirm Linux and macOS local binaries, browser behavior, production PostgreSQL behavior, and real client interoperability through their respective gates.
- Keep the spike in `verification/tech-stack/`. The fixtures define no public product routes, schemas, compatibility claims, or auth behavior.
- Approved by the owner on 2026-11-27 after consolidating Wave 1 evidence. DEC-006 and DEC-007 remain the authority for the product stack and persistence. This ADR selects dependency pins and fixture settings without changing those decisions, and does not approve production implementation or replace contract and release gates.
