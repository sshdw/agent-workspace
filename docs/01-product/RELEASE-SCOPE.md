# Release scope

- Status: draft trace of approved release boundaries
- Owner: Product owner
- Revision: 1
- Date: 2026-11-27
- Scope authority: [Concept §44](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-002](../../DECISION-LOG.md)

All feature groups in the [registry](FEATURE-REGISTRY.md) contribute to the first release. All 25 E2E scenarios are mandatory. A production release requires functioning deployment and restore, security and permission guarantees, real cross-harness flows, and operational evidence. Record exact revisions, environments and observed results for the contracts under test.

Stage 0 establishes specification and implementation readiness through independent review, runnable contract checks, isolated PoCs and executable test plans. Product E2E evidence remains pending until product targets exist. A check on a schema, synthetic fixture or isolated provider probe cannot replace an operational run.

The first supported quota adapter must be verified live through the actual integration. OQ-007 remains the evidence gate for provider selection and E2E-25. Availability gaps must be visible and normal coordination must remain usable. The authoritative deferred and optional scope is in the concept and [non-goals](NON-GOALS.md). A proposed cut requires explicit owner change control.

[Open gates](../00-governance/OPEN-QUESTIONS.md) · [Traceability](../00-governance/REQUIREMENT-TRACEABILITY.md)
