# ADR-0005 — Quota evidence and internal budgets

- Status: proposed Stage 0 contract alignment
- Owner: Usage contract owner
- Revision: 1
- Date: 2026-11-28
- Requirements: [Concept §§30–35](../../../AGENT-WORKSPACE-CONCEPT.md), [DEC-002/007/008](../../../DECISION-LOG.md), [OQ-007](../../00-governance/OPEN-QUESTIONS.md#oq-007--resolve-the-quota-release-evidence-target)

## Decision

Persist the transport observation that rate limiting occurred separately from computed availability. A generic rate-limit signal proves neither remaining balance nor exhaustion. Keep source provenance and exact window metadata. [Usage contract](../../04-integrations/USAGE-QUOTA-SPEC.md)

Store internal budget names, amount, unit, window timing, and effective settings in immutable revisions. Use a separate ledger for verified attributable additive usage. The application books each applicable contribution under the workspace clock, with a stable approved source identity and event key, exact quantity and unit, measurement timestamp, source observation, and budget revision. Serialize the check and write with command idempotency. A stable measurement contributes at most once to each applicable budget. Distinct approved scopes may intentionally see the same attributable contribution. Budgets express internal policy and cannot grant additional external quota or spending permission.

For fixed windows, retain an explicit reset anchor and duration. For rolling windows, retain duration and keep reset anchor null. Unknown semantics never drive a hard eligibility decision by themselves. Require compatible units and stable comparable timing before aggregating verified observations into a budget. Changing the metric or unit requires a new budget identity. A name, limit or settings revision preserves history. A changing provider percentage or cumulative pool counter cannot be substituted for additive attributed evidence.

## Alternatives and evidence

Using cumulative pool snapshots for budget entries would double count previously observed usage and attribute account-wide activity to the wrong project. Using in-memory counters would lose idempotency across restart. The initial design uses PostgreSQL relationships and verified sources. Optional reservations remain outside the chosen mechanism. Provider promotion and E2E-25 remain blocked by OQ-007. This decision does not claim a provider can yet supply additive evidence.

[Persistence schema](../../03-contracts/DATABASE-SCHEMA.md) · [Privacy](../../05-reliability-security/PRIVACY-TELEMETRY.md)
