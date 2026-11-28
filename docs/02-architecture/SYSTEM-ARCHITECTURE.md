# System architecture

- Status: proposed Stage 0 foundation
- Owner: Stage 0 architecture owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept §§3–8, 36–44](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-001–011](../../DECISION-LOG.md)

A self-hosted Team Hub is the authority for shared workspace state. A modular Rust application owns domain command dispatch, trusted authorization, transaction orchestration, HTTP transport, and maintenance jobs. A React/TypeScript SPA consumes the same authorized contracts as machine clients. Native CLI and optional Runner processes remain beside the repository and local harness. On the wire Hub exposes REST JSON, SSE, and HTTP MCP. The CLI exposes stdio MCP for local clients.

| Boundary | Authoritative state and behavior |
| --- | --- |
| Hub | Workspace membership and resource grants, task ownership, workflow, policy, review and audit. Every mutation evaluates current server-side permission, validates invariants, then uses the persistence boundary. |
| PostgreSQL | Canonical transactional data, idempotency records, contiguous workspace event positions, and authorized audit queries. Notifications are wake hints. |
| Artifact store | Immutable verified bytes addressed by digest. PostgreSQL records authorization and logical links. Publication and deletion use recoverable cross-store coordination. |
| Local worker | Git working tree, branch and patch operations, local provider credentials and optional process enforcement. Hub stores Git references and observations. |
| Provider | Actual quota and process capability evidence. Hub retains normalized observations and their provenance with honest unknown and stale states. |
| Browser and other clients | Presentation, command composition, cache, reconnect and explicit human decisions. Hub authorizes actions and supplies canonical state. |

## Failure boundaries

Loss of a client or LLM must leave work durable and transferable. Losing a lease rejects fenced writes at Hub even if an old process remains alive. A lost HTTP response can be reconciled by idempotency and authorized durable state. External operations with unknown outcomes require reconciliation before another attempt. Hub events replay from PostgreSQL after interruption and resynchronize through a coherent snapshot when the cursor is unusable. A single-node deployment accepts a node-loss outage and needs verifiable backup and restore. No numerical availability claim is made without a measurement.

## Cross-cutting constraints

Default deny across workspaces and projects. Treat messages, notes, patches and external observations as untrusted data. No content authorizes a command. Keep provider subscription credentials out of Hub. Authorized human review applies to exact result versions and sensitive decisions. Optional capabilities, orchestration and provider adapters can fail or be absent while basic access survives.

[Ownership](MODULE-BOUNDARIES.md) · [Data flows](DATA-FLOW.md) · [Technical selections](TECH-STACK.md) · [Coordination ADR](ADR/ADR-0004-DOMAIN-BOUNDARIES.md) · [Threat model](../05-reliability-security/THREAT-MODEL.md)
