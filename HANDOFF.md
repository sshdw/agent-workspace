# Repository handoff

- Status: Stage 0 preparation and evidence
- Owner: Product owner
- Revision: 2
- Date: 2026-11-28

The English [Concept, Revision 2](AGENT-WORKSPACE-CONCEPT.md) is the normative product specification. The Russian reference provides a translation. [DEC-001–011](DECISION-LOG.md) retain their approval and precedence. [AGENTS.md](AGENTS.md) governs all contributors. This handoff points to each authority and does not amend it.

## Where to resume

Use the [documentation index](docs/00-governance/DOC-INDEX.md) and [Developer #2 handoff](docs/07-engineering/DEV2-HANDOFF.md). Consult the [roadmap](docs/07-engineering/IMPLEMENTATION-ROADMAP.md), [task registry](docs/07-engineering/TASK-REGISTRY.md) and [requirement traceability](docs/00-governance/REQUIREMENT-TRACEABILITY.md) before choosing work.

The owner approved the technology baseline, same-worktree overlap/override policy and scheduling hold model. The detailed Stage 0 contracts and proposed packages require the applicable review and final acceptance before product changes. OQ-007 remains an evidence gate for production provider adapter selection. [ADR-0001](docs/02-architecture/ADR/ADR-0001-TECH-STACK.md) · [ADR-0004](docs/02-architecture/ADR/ADR-0004-DOMAIN-BOUNDARIES.md) · [Open questions](docs/00-governance/OPEN-QUESTIONS.md)

Run the executable Stage 0 checks separately from verification PoCs and pending product acceptance. Preserve audited tool versions and exact outcomes. A PoC or validation pass does not establish product or provider readiness. [Stage 0 checks](tests/stage0/README.md) · [Pending product suite](tests/pending/README.md)

Wave 3–5 readiness authoring on branch `task/0-wave-3-5-readiness` adds `docs/04-integrations/*`, `docs/06-frontend/*`, `docs/07-engineering/*` (including `TASK-01`–`TASK-12`), `docs/08-operations/*`, and extended validators. **Stage 0 implementation readiness** is distinct from v1.0 **production readiness**. OQ-007 stays open until supported live quota evidence exists; [RELEASE-CHECKLIST](docs/08-operations/RELEASE-CHECKLIST.md) records the blocker explicitly.

## Contribution boundaries

Work only in the authorized checkout. Use the local Codex or Antigravity routing guide for execution when available. Keep local routing, runtime state, environment files and credentials out of commits. Refer to the shared [agent workflow](docs/07-engineering/AGENT-WORKFLOW.md) and [review gates](docs/07-engineering/REVIEW-GATES.md) for durable project practice. Escalate any requirement conflict, scope reduction or security-boundary change before dependent work starts.
