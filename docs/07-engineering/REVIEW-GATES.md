# Review gates

Status **Draft** · Owner **Engineering lead (Participant 1)** · Revision **1** · 2026-11-28  
Requirements [Concept §§21, 44, 47–49](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-011](../../DECISION-LOG.md#dec-011--default-policy-for-resource-locks-and-review-gates-tbd-09--tbd-11-baseline), [change control](../00-governance/CHANGE-CONTROL.md).

These gates govern engineering contributions. Hub task-review policy comes from [state machines](../03-contracts/STATE-MACHINES.md#reviews-and-evidence), [permissions](../05-reliability-security/PERMISSIONS.md) and the machine-readable wire contract.

| Gate | Accountable party | Required evidence |
| --- | --- | --- |
| Scope and readiness | Orchestrator and package owner | Approved input contracts, dependencies and actual paths, task/requirement IDs, exact changes allowed, proposed test runs, classified risk and known gaps. |
| Implementation checks | Implementer | Relevant tests and exact observed results, edge coverage, source provenance, migration/compatibility impact, pending checks and blockers. |
| Local gate and current-head CI | Orchestrator | Relevant commands from [test strategy](TEST-STRATEGY.md) and observed CI on the reviewed SHA. Stage 0 checks validate Stage 0 artifacts. Product and integration gates require a real runtime. Record unexpected skip/missing CI as incomplete. |
| Independent review | Reviewer with fresh context | Inspect exact head diff, contracts and reproducible evidence independently. Check limits, concurrency, retries, authorization, offline/restart, stale data, unknown outcomes, provenance and scope. Return SHA-bound `MERGE`, `FIX + file:line` or `ESCALATE: reason`. New changes invalidate prior approval for the affected evidence even if the result looks the same. |
| Critical or architecture review | Authorized independent human | Explicit approval bound to the reviewed SHA and contract impact. Require proof for isolation, credential, durability, release, destructive migration or recovery assertions when affected. Record alternatives and rejected options for contract decisions. |
| Real UI QA | Independent reviewer and owner | Review real-build screenshots or recordings plus browser evidence for the current implementation at the required viewports and states. Record visible/interactive checks against approved specs, accessibility, offline/resync and authorization loss. Owner resolves visual judgment. |
| Production release | Release owner and authorized independent human | [Acceptance matrix](ACCEPTANCE-CRITERIA.md) E2E-01–25 with actual evidence, security/data-loss/authorization defects resolved, versioned compatibility, deployment, rollback and timed restore, known limits, coverage and performance evidence, approval of the specific release candidate. |

Use [workflow](AGENT-WORKFLOW.md) to route review findings and defer only the affected scope when a contract decision is missing. Require a green gate and the required independent approvals before merging or deploying. A reviewer who implemented the change cannot supply independent approval. Record the human approval and observed head SHA together.
