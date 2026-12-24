# Implementation task registry

Status **Draft** · Owner **Engineering lead (Participant 1)** · Revision **1** · 2026-11-28  
Requirements [Concept §§45–50](../../AGENT-WORKSPACE-CONCEPT.md#45-roles-and-order-of-work), [requirement trace](../00-governance/REQUIREMENT-TRACEABILITY.md), [roadmap](IMPLEMENTATION-ROADMAP.md).

## Package readiness

`draft → ready → in_progress → review → done`. Mark an affected path `blocked` with the missing evidence or decision, owner and downstream effects. Withdraw readiness when a prerequisite changes. The draft packages are implementation instructions for after Stage 0, subject to owner approval of the contracts they consume. TASK-01 is the first readiness candidate at that approval. A downstream package can enter preparation independently where its contract is approved and a reviewed fixture covers the boundary for development tests. Promote to `ready` for the declared scope only after verifying the approved contracts, ready dependencies or approved development-only substitutes, exact scoped files, traces, source provenance and observable checks. Live integrations and final product gates always require their real dependencies.

The status column records the registry’s reported implementation state and its stated scope; the `Status **Draft**` metadata in each task package describes the package document, not a matching implementation status. These entries are not themselves SHA-bound independent review or approval records. Verify the applicable evidence and review gates for the exact scope before relying on or advancing a status.

Historical, scope-limited records include [TASK-09 routing](integration-evidence/task09-routing/README.md), [TASK-09 workflows](integration-evidence/task09-workflows/README.md), [TASK-10 integration](integration-evidence/TASK-10.md), and the [TASK-11 restore rehearsal](../08-operations/evidence/TASK-11.md). Their recorded SHAs and limitations do not establish evidence for a later candidate.

The edges below are the hard merge and product execution order. All nodes inherit the Stage 0 approval prerequisite. A direct prerequisite also supplies its ancestors. Cross-cutting E2E execution dependencies are explicit in [acceptance](ACCEPTANCE-CRITERIA.md).

| Package | Accountable human | Direct prerequisites | Status |
| --- | --- | --- | --- |
| [TASK-01-FOUNDATION](tasks/TASK-01-FOUNDATION.md) | Participant 1 | Stage 0 owner approval | Done |
| [TASK-02-IDENTITY](tasks/TASK-02-IDENTITY.md) | Participant 2 | TASK-01-FOUNDATION | Done |
| [TASK-03-GATEWAY](tasks/TASK-03-GATEWAY.md) | Participant 2 | TASK-02-IDENTITY | Done |
| [TASK-04-COORDINATION](tasks/TASK-04-COORDINATION.md) | Participant 1 | TASK-03-GATEWAY | Done |
| [TASK-05-RELIABILITY](tasks/TASK-05-RELIABILITY.md) | Participant 1 | TASK-04-COORDINATION | Done |
| [TASK-06-KNOWLEDGE-ARTIFACTS](tasks/TASK-06-KNOWLEDGE-ARTIFACTS.md) | Participant 2 | TASK-05-RELIABILITY | Done |
| [TASK-07-USAGE](tasks/TASK-07-USAGE.md) | Participant 1 | TASK-05-RELIABILITY | Done. Fixture pools, observations, budgets, alerts, and claim gating landed. The live host telemetry adapter and E2E-25 remain blocked on OQ-007. |
| [TASK-08-GIT-REVIEWS](tasks/TASK-08-GIT-REVIEWS.md) | Participant 2 | TASK-06-KNOWLEDGE-ARTIFACTS | Done for the fixture path. Reported and verified git links, worktree overlap through the existing matrix, version-bound reviews, and external intent/submit/unknown/reconcile are implemented. Git link rows stay at revision 1. Provider connectors and host attestation are UNVERIFIED. There is no Hub checkout. E2E-10/18 product path is tested; live provider and cross-host evidence are NOT_RUN. |
| [TASK-09-HUMAN-UI](tasks/TASK-09-HUMAN-UI.md) | Participant 2 | TASK-07-USAGE, TASK-08-GIT-REVIEWS | In progress. `apps/web` SPA routes, OpenAPI client, bounded event poll (`live: false`), usage OQ-007 banner, and Vitest state tests landed. Browser visual QA and E2E-16/22 are NOT_RUN. Live provider usage remains blocked on OQ-007. |
| [TASK-10-INTEGRATION](tasks/TASK-10-INTEGRATION.md) | Participant 1 | TASK-09-HUMAN-UI | Draft. Earlier dogfooding permitted by the roadmap. |
| [TASK-11-PRODUCTION-VALIDATION](tasks/TASK-11-PRODUCTION-VALIDATION.md) | Participant 1 | TASK-10-INTEGRATION | Draft |
| [TASK-12-RELEASE](tasks/TASK-12-RELEASE.md) | Participant 1 | TASK-11-PRODUCTION-VALIDATION | Draft; release execution blocked by OQ-007 and pending validation/authorization. |

Integration consumers use the common type, wire and authorization contracts. When an implementation appears to require an unapproved choice, record it in [open questions](../00-governance/OPEN-QUESTIONS.md) and continue independent scope. [Review gates](REVIEW-GATES.md) define the evidence needed for `done`.
