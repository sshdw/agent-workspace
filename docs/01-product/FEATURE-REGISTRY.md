# Feature registry

- Status: draft Stage 0 mapping
- Owner: Product owner
- Revision: 1
- Date: 2026-11-27
- Requirement authority: [Concept §44](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-002](../../DECISION-LOG.md)

| ID | Required v1.0 behavior | Concept sections | Primary E2E |
| --- | --- | --- | --- |
| REQ-01 | Multi-human workspaces, existing Git projects, memberships and project isolation | §§3, 9, 22, 39 | E2E-01, E2E-16 |
| REQ-02 | Human sessions, scoped agent credentials, current server authorization and revocation | §§4, 6–7, 9, 39–40 | E2E-16, E2E-17 |
| REQ-03 | Registry, agent/session presence, capabilities and durable subagent lineage | §§6–11 | E2E-03, E2E-12 |
| REQ-04 | Versioned REST, SSE, local and HTTP MCP, CLI and adapter contract | §§5–8, 28, 42 | E2E-01–03, E2E-11, E2E-23 |
| REQ-05 | Task graph, readiness, exclusive claims, assignment, pause, result and handoff | §§12–14, 24–26, 36, 38 | E2E-04–05, E2E-07, E2E-15, E2E-21 |
| REQ-06 | Resource claims, conflict detection, advisory risk and verified enforcement distinction | §§15, 22, 39 | E2E-06 |
| REQ-07 | Communication, inbox, relevant subscriptions, replay, ACK and resync | §§16–17, 23, 28–29 | E2E-09, E2E-11, E2E-19 |
| REQ-08 | Knowledge types, versions, status, sources and scope-filtered context | §§18, 20–21 | E2E-13, E2E-17 |
| REQ-09 | Files, artifacts, versions, validated upload and authorized download | §§19, 25, 39, 43 | E2E-08, E2E-20, E2E-24 |
| REQ-10 | Review workflow, exact result provenance and explicit policy | §§21–23 | E2E-18 |
| REQ-11 | Checkpoints, leases, fencing, external uncertainty and durable recovery | §§24–29 | E2E-07–10, E2E-19–20 |
| REQ-12 | Existing Git links, provenance and unknown outcome reconciliation | §§22–23, 26–29 | E2E-06, E2E-10 |
| REQ-13 | Quota pools, freshness, scheduling and UI with a real supported provider adapter | §§30–35 | E2E-03, E2E-14–15, E2E-25 |
| REQ-14 | Human controls, accessible SPA and capability-gated external controls | §§36–39 | E2E-18, E2E-21–22 |
| REQ-15 | Attributed audit, provenance and tenant-scoped timeline | §§23, 39–40 | E2E-02, E2E-12, E2E-16–17 |
| REQ-16 | Reproducible deployment, backup/restore, operations and measurable readiness gates | §§41–44 | E2E-19–20, E2E-23–24 |
| REQ-17 | Documentation, traceability, provenance, task packages and independent verification | §§45–50, 52–55 | E2E-01–25 |

[Release scope](RELEASE-SCOPE.md) · [Traceability](../00-governance/REQUIREMENT-TRACEABILITY.md)
