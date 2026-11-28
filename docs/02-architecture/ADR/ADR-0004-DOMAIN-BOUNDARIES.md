# ADR-0004 — Domain boundaries and coordination policy

- Status: approved coordination decisions, proposed module topology pending foundation review
- Owner: Stage 0 architecture owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept §§4, 12–15, 21, 24–29, 38–42](../../../AGENT-WORKSPACE-CONCEPT.md), [DEC-005, DEC-007, DEC-009–011](../../../DECISION-LOG.md)

## Module topology

Use a modular Rust Hub with explicit application commands, a PostgreSQL transaction boundary and in-process jobs. The API and HTTP MCP share the domain entry point. Local clients retain their local state and external integrations. Keep module ports private unless consumers require a versioned boundary. Persistent events live in PostgreSQL. `LISTEN/NOTIFY` reduces wake latency and cannot replace durable replay. [Module ownership](../MODULE-BOUNDARIES.md)

Partitioning into remote services would introduce distributed transactions, failure coordination, and more operations for the initial team. A queue or graph database is unnecessary for this topology. Revisit service extraction only with measured scaling or trust-boundary evidence.

## Approved resource conflict policy

The owner approved OQ-003 on 2026-11-27 as the interpretation of DEC-011. Treat overlapping paths inside the same worktree as a conflict. Block the claim or require an explicit authorized override with a reason in the audit record. For confirmed distinct worktrees on the same canonical branch, record an advisory logical or merge-risk warning and allow acquisition. A claimed worktree distinction without verified identity cannot obtain the distinct-worktree exception. Never infer physical isolation from an advisory record. Wave 3 defines platform path normalization and identity evidence, and subsequent tests verify the distinction using real Git. [OQ-003](../../00-governance/OPEN-QUESTIONS.md#oq-003--decide-precedence-for-overlapping-paths-in-different-worktrees-on-the-same-branch)

## Approved task pause policy

The owner approved OQ-004 on 2026-11-27. Pause is a scheduling hold that rejects new assignment and claims. It preserves the task state axis and does not stop an external process. The state and concurrency contracts define which incumbent lease operations remain permitted and which expiry or release invalidates them. Resume clears the hold under authorization and never revives an expired fence. Process control is a separate capability-gated operation with requested, acknowledged, confirmed, failed, and unknown outcomes. [OQ-004](../../00-governance/OPEN-QUESTIONS.md#oq-004--specify-task-pause-and-external-process-control)
