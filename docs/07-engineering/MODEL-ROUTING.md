# Shared engineering model routing

Status **Draft** · Owner **Engineering lead (Participant 1)** · Revision **1** · 2026-11-28  
Requirements [Concept §§45–46, 49–50](../../AGENT-WORKSPACE-CONCEPT.md#45-roles-and-order-of-work), [workflow](AGENT-WORKFLOW.md), [review gates](REVIEW-GATES.md).

This file describes the team's development process. Participant-specific provider/model IDs, effort values, quotas, local state and tool invocation are configured in the local runtime guides. Product agents select their own harness and model subject to approved permissions and declared capabilities. The Hub has no required model or orchestrator dependency.

| Risk class | Default work routing |
| --- | --- |
| Routine | Settled low-coupling edits. Use the local routine implementer and an independent reviewer. Escalate conceptual failure to the primary implementation model. |
| Complex Standard | New interfaces, typed integration handlers, ordinary migrations or real SPA flows. Use the primary implementation model with independent review. |
| Complex Heavy | Multi-module contracts, quota, graph scheduling or durable events. Use the higher-reasoning primary model from the start and require review of affected invariants. |
| Critical | Auth, ACLs, revocation, Runner/process safety, irreversible migrations, byte publication and restore. Use higher-reasoning dispatch, independent review and approval from an authorized independent human. |

Classify by actual changes and failure impact using the [roadmap stage mapping](IMPLEMENTATION-ROADMAP.md#delivery-gates-and-dependencies) as the baseline. The Orchestrator records the classification and review head. Dispatch one implementer per tree and allow at most two disjoint isolated writers or two conflict-free read-only agents. Use a fresh reviewer context and bounded relevant diff. Follow the local escalation ceiling for specific fixes and owner decisions. Model availability or quota exhaustion changes capacity. It supplies no approval, compatibility or acceptance evidence.

The Stage 0 smart gate runs `python -B tests/stage0/check_contracts.py` and uses `Stage 0 contracts / contracts` for isolated PostgreSQL contract evidence. Run `python -B tests/pending/run_acceptance.py` for scenario inventory and pending status. Request `Stage 0 PostgreSQL PoC / postgres-poc` for affected spike changes. Use the [test strategy](TEST-STRATEGY.md) for required evidence and the product gate proposals that Stage 1 must implement.
