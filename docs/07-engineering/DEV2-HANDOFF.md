# Developer #2 handoff

- Status: Release continuation; Stage 0 evidence retained below
- Owner: Product owner
- Revision: 4
- Date: 2026-12-24
- Entry points: [Concept §§45–50](../../AGENT-WORKSPACE-CONCEPT.md), [AGENTS.md](../../AGENTS.md), [task registry](TASK-REGISTRY.md)

Begin with the [canonical concept](../../AGENT-WORKSPACE-CONCEPT.md), [release scope](../01-product/RELEASE-SCOPE.md), [decision log](../../DECISION-LOG.md), [task registry](TASK-REGISTRY.md), [review gates](REVIEW-GATES.md), and [release checklist](../08-operations/RELEASE-CHECKLIST.md). Follow package prerequisites and verify implementation and evidence for the exact candidate before advancing a gate. The registry records TASK-01–07 as done, TASK-08 done for the fixture path, TASK-09 in progress, and TASK-10–12 as draft. Scoped [Chromium routing and Git screenshot evidence](integration-evidence/task09-routing/README.md) and [workflow observations](integration-evidence/task09-workflows/README.md) exist; full candidate visual acceptance and product E2E-16/22 remain pending; live provider usage and E2E-25 remain blocked on OQ-007. TASK-08 live provider and cross-host evidence remain NOT_RUN. See the registry for the limits of each status.

The optional local planning pack is at `.ai/RELEASE-PLAN-V2/`; it is not a source of approved contracts. Resolve conflicts through the established governance process.

## Historical development baseline (2026-12-24)

At `ff90866fa7fe2837b352e0c2602afeee7d3ad10d`, the static route inventory recorded 176 OpenAPI operations, 103 explicit production routes and 73 missing routes; it does not establish runtime parity. [Product CI](https://github.com/sshdw/agent-workspace/actions/runs/51509577629) and [Stage 0 contracts CI](https://github.com/sshdw/agent-workspace/actions/runs/51509577620) succeeded on that SHA. The acceptance inventory reported 31 definitions `NOT_RUN` without a configured real product driver. PR #32 was an unmerged draft at that cutoff. These are historical development observations, not candidate or release evidence. See the [Stage 0 checks](../../tests/stage0/README.md) and [pending product acceptance](../../tests/pending/README.md).

## Evidence already available

- Wave 1 supplied pinned [reference implementations](../04-integrations/REFERENCE-IMPLEMENTATIONS.md), the [approved stack](../02-architecture/ADR/ADR-0001-TECH-STACK.md), and isolated Rust, frontend, and provider evidence. Detailed versions and test limits are in the [stack evidence](../02-architecture/TECH-STACK.md).
- The independently reviewed Wave 2 contract candidate passed its [Ubuntu PostgreSQL and document run](https://github.com/sshdw/agent-workspace/actions/runs/46159733108) on commit `1a5719abe4c6532f9e6342e87b65ee56121450c5`. This validates the tested schema constraints and documents. Product concurrency, recovery, auth and runtime acceptance remain pending.
- The [Git primitive PoC](../../verification/git-worktree/README.md) verifies exact worktree identity, same-branch independent checkouts and portable patch application on the recorded environment. TASK-08 implements worktree overlap checks for the fixture path through the existing matrix; live provider connector and host acceptance remain pending. See [TASK-08](tasks/TASK-08-GIT-REVIEWS.md) and the [registry](TASK-REGISTRY.md).
- Codex remains a pilot MCP client. Its App Server quota read is **research only** (not a production telemetry source). **Antigravity CLI 1.5.19** has **live** Five Hour and Weekly rows via owner-executed `agy -p "/usage"` (2026-11-28); reproduce with `verification/provider-quota/check-antigravity.ps1`. **Claude Code** status-line probe remains `NOT_RUN`. **OQ-007** is **partially closed** for Stage 0; it stays open for TASK-07 Hub adapter, E2E-25, and release sign-off. Implement honest `unknown`/`stale` everywhere else. [Provider evidence](../04-integrations/PROVIDER-COMPATIBILITY.md) · [Release checklist](../08-operations/RELEASE-CHECKLIST.md) · [TASK-07](tasks/TASK-07-USAGE.md) · [TASK-12](tasks/TASK-12-RELEASE.md)
- **Historical Stage 0 handoff:** Stage 0 completed after the Antigravity evidence update; TASK-01 was the initial implementation package. Its current status is recorded in the [task registry](TASK-REGISTRY.md).
- Stage 0 operations baseline lives in [deployment](../08-operations/DEPLOYMENT.md), [observability](../08-operations/OBSERVABILITY.md), [SLO/capacity](../08-operations/SLO-CAPACITY.md), [runbooks](../08-operations/RUNBOOKS.md), [incident response](../08-operations/INCIDENT-RESPONSE.md). A [local development restore rehearsal](../08-operations/evidence/TASK-11.md) exists; production installation and the timed staging restore drill remain pending.
- The twelve implementation packages are under [tasks/](tasks/). Follow [TASK-REGISTRY.md](TASK-REGISTRY.md) for current statuses and prerequisites.

## Division of work

Developer #1 guards the Stage 0 baseline, integration evidence, operations, review and acceptance. Assign current implementation slices after ownership and package prerequisites are confirmed. Start parallel work only on the independent lanes the roadmap identifies. Use separate branches or worktrees and explicit ownership. Do not let one person or agent independently approve its own changes.

Start each pull request by checking task scope, package contract and actual file tree. Run the relevant exact commands and store non-secret evidence. Share a reproducible evidence summary via the pull request and the durable documentation when it changes a claim. The test strategy distinguishes current contracts, isolated PoCs and pending runtime acceptance. [Test strategy](TEST-STRATEGY.md) · [Review gates](REVIEW-GATES.md)

## Highest-risk handoff points

- Central authorization is checked at every mutation and protected transport handoff. Revoke under the appropriate authority and workspace fences.
- Compare live lease generation, exact worker and revision before protected writes. Retained hold expiry cannot be extended.
- Publish no external outcome until the responsible source verifies it. Unknown operations, quarantined resources and incomplete recovery have explicit states.
- Preserve distinction between advisory coordination and tested process or filesystem enforcement.
- Keep local provider secrets outside Hub and preserve the full v1.0 scope and 25 release scenarios.
- Product readiness needs actual deployment, two-harness use, supported quota evidence, and a measured isolated restore. Advance only the gates with recorded evidence.

[Permissions](../05-reliability-security/PERMISSIONS.md) · [Concurrency](../05-reliability-security/CONCURRENCY-SPEC.md) · [Release scope](../01-product/RELEASE-SCOPE.md) · [Pending E2E manifest](../../tests/pending/cases.json)
