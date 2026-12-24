# Repository handoff

- Status: Agent Workspace release continuation
- Owner: Product owner
- Revision: 4
- Date: 2026-12-24

The English [Concept, Revision 2](AGENT-WORKSPACE-CONCEPT.md) is the normative product specification. The Russian reference provides a translation. [DEC-001–011](DECISION-LOG.md) retain their approval and precedence. [AGENTS.md](AGENTS.md) governs all contributors. This handoff points to each authority and does not amend it.

## Historical development baseline (2026-12-24)

At `ff90866fa7fe2837b352e0c2602afeee7d3ad10d`, the static route inventory recorded 176 OpenAPI operations, 103 explicit production routes and 73 missing routes; it does not establish runtime parity. [Product CI](https://github.com/sshdw/agent-workspace/actions/runs/51509577629) and [Stage 0 contracts CI](https://github.com/sshdw/agent-workspace/actions/runs/51509577620) succeeded on that SHA. The acceptance inventory reported 31 definitions `NOT_RUN` without a configured real product driver. PR #32 was an unmerged draft at that cutoff. These are historical development observations, not candidate or release evidence. See the [Stage 0 checks](tests/stage0/README.md) and [pending product acceptance](tests/pending/README.md).

## Where to resume

Use the [documentation index](docs/00-governance/DOC-INDEX.md) and [Developer #2 handoff](docs/07-engineering/DEV2-HANDOFF.md). Consult the [roadmap](docs/07-engineering/IMPLEMENTATION-ROADMAP.md), [task registry](docs/07-engineering/TASK-REGISTRY.md) and [requirement traceability](docs/00-governance/REQUIREMENT-TRACEABILITY.md) before choosing work.

The owner approved the technology baseline, same-worktree overlap/override policy and scheduling hold model. **Stage 0 implementation readiness is complete** (Waves 0–5 on `main`, PR #3 merged). The [task registry](docs/07-engineering/TASK-REGISTRY.md) records TASK-01–07 as done, TASK-08 done for the fixture path, TASK-09 in progress, and TASK-10–12 as draft. Resume from the relevant package and its prerequisites, not the historical Stage 0 starting point. **OQ-007** is partially satisfied for Antigravity live window observation; it remains an evidence gate for **v1.0 production** adapter approval and E2E-25. [ADR-0001](docs/02-architecture/ADR/ADR-0001-TECH-STACK.md) · [ADR-0004](docs/02-architecture/ADR/ADR-0004-DOMAIN-BOUNDARIES.md) · [Open questions](docs/00-governance/OPEN-QUESTIONS.md) · [Provider evidence](docs/04-integrations/PROVIDER-COMPATIBILITY.md)

Run the executable Stage 0 checks separately from verification PoCs and pending product acceptance. Preserve audited tool versions and exact outcomes. A PoC or validation pass does not establish product or provider readiness. [Stage 0 checks](tests/stage0/README.md) · [Pending product suite](tests/pending/README.md)

Waves 3–5 landed in [PR #3](https://github.com/sshdw/agent-workspace/pull/3). Antigravity live quota evidence (2026-11-28) is recorded in [provider compatibility](docs/04-integrations/PROVIDER-COMPATIBILITY.md). **Stage 0 implementation readiness** is distinct from v1.0 **production readiness**; see [RELEASE-CHECKLIST](docs/08-operations/RELEASE-CHECKLIST.md) for remaining OQ-007 product gates.

## Contribution boundaries

Work only in the authorized checkout. Use the local Codex or Antigravity routing guide for execution when available. Keep local routing, runtime state, environment files and credentials out of commits. Refer to the shared [agent workflow](docs/07-engineering/AGENT-WORKFLOW.md) and [review gates](docs/07-engineering/REVIEW-GATES.md) for durable project practice. Escalate any requirement conflict, scope reduction or security-boundary change before dependent work starts.
