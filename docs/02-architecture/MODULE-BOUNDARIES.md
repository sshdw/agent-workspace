# Module boundaries

- Status: proposed Stage 0 foundation
- Owner: Stage 0 architecture owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept §41](../../AGENT-WORKSPACE-CONCEPT.md), [architecture decision](ADR/ADR-0004-DOMAIN-BOUNDARIES.md)

| Module | Sole decision or store ownership | Dependencies and output |
| --- | --- | --- |
| Identity/Access | Principals, sessions, memberships and grants | Supplies authoritative actor and permissions to every command and protected read. |
| Workspace/Projects | Workspace, project, repository links and policy | Scopes registry, task, resource, knowledge, audit and integration references. |
| Registry | Agent identity, lineage, registration, capabilities and presence | Supplies effective capability plus session eligibility to scheduler and process controls. |
| Tasks/Scheduler | Tasks, graph, assignment, claims, holds and handoff transitions | Commands call Access, Registry, Resource and Reliability ports. Quota inputs yield policy decisions without invoking a provider. |
| Resource Coordination | Normalized claims, locks, warnings and audited override decisions | Uses authorized workspace/repository identity and lease associations. Git contributes worktree evidence. |
| Reliability | Lease fencing, checkpoints, recovery and external outcome reconciliation | Uses Tasks and Artifacts through domain commands. Publishes bounded recovery work. |
| Communication/Events | Messages, inbox, subscriptions and ordered delivery | Reads committed outbox events and checks current recipient ACL. Owns acknowledgments and cursor validation. |
| Knowledge/Context | Notes, decisions, versions, searchable references and context selection | Access filters results and source versions. Treats supplied text as inert evidence. |
| Artifacts | Blob states, file references, integrity and retention workflow | Uses store port for immutable bytes and Access for each logical publication/retrieval. |
| Usage/Quota | Pools, sharing, observations, freshness, budgets and alerts | Receives authorized normalized reports. Supplies eligibility data and reasons to scheduler. |
| Git/Reviews | Git references, external verification and result-bound reviews | Local command execution remains outside Hub. The domain records versioned outcomes. |
| Audit | Append-only attributed audit and authorized timeline queries | Accepts audited facts in the command transaction. Search and exports obey current grants. |
| Integration Gateway | REST, SSE, MCP, CLI mapping and adapter version negotiation | Translates requests into shared command/query types. No independent business policy. |
| Human UI | Navigation, rendering, cache, confirmation and feedback | Consumes authorized REST and SSE. All mutations go through the Hub. |
| Jobs/Operations | Job scheduling, retries, maintenance, restore and readiness | Dispatches authorized internal commands and preserves fences, durable job state and safety gates. |

Only the owner module mutates its aggregate through the application domain. For a multi-owner transaction, the application command owns orchestration, passes a single transaction context to each participant, and publishes the outcome and audit atomically. Tasks owns claim, handoff and cancellation. Reliability owns expiry and recovery commands while Tasks still owns task transitions. Integration code has no table write access. Shared kernel carries value types and errors. Persistence and transport each translate at their boundary. Domain code does not import transport DTOs, generated OpenAPI classes, SQL row shapes, or client cache structures.

[Repository layout](REPOSITORY-STRUCTURE.md) · [Persistence contract](../03-contracts/DATABASE-SCHEMA.md) · [Concurrency](../05-reliability-security/CONCURRENCY-SPEC.md)
