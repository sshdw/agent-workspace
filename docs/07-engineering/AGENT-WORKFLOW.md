# Agent workflow

Status **Draft** · Owner **Engineering lead (Participant 1)** · Revision **1** · 2026-11-28  
Requirements [Concept §§45–49](../../AGENT-WORKSPACE-CONCEPT.md#45-roles-and-order-of-work), [repository rules](../../AGENTS.md), [change control](../00-governance/CHANGE-CONTROL.md).

1. The accountable human selects a ready package from the [registry](TASK-REGISTRY.md), agrees on permissions and branch scope with the other participant, and records the decision. The Orchestrator reads the binding inputs, validates scope and dependency state, classifies the risk and prepares the branch/worktree.
2. The Orchestrator states role, stage/PR, round, exact allowed files, binding references, deliverable, stop conditions and tool-configured model and effort in the dispatch. The Implementer reads the sources, stages scoped changes and reports targeted checks. The Orchestrator owns Git/PR actions and captures real-build screens. Use a single writer per tree. Two disjoint worktrees or two independent read-only slices may run in parallel under the local routing rules.
3. Surface a missing or contradictory contract under [change control](../00-governance/CHANGE-CONTROL.md), with the files, impact, options and owner decision needed. Continue independent work. Changes to approved interfaces require owner approval, dependent schemas, consumers, tests and a compatible migration where applicable.
4. Run the [applicable gates](REVIEW-GATES.md) and attach reproducible results to the exact candidate. The Orchestrator checks current-head CI, passes a bounded diff to a fresh independent Reviewer, requests authorized human approval where required, and tracks any targeted follow-up. Retest and rereview affected changes before merge.
5. Record what actually shipped, reviewed, tested and remains pending using the report below. The next implementer receives the current package, approvals, scope, exact runnable commands, contract references, unresolved edges and remaining tests without needing the previous agent process.

## Task report

```text
Requirement/task IDs:
Implemented:
Changed files (actual):
Evidence and source provenance:
Tests executed (command, environment, exit status, observed result):
Not run (reason):
Known limitations or blockers:
Approved contract changes:
Independent review, head SHA and next owner or action:
```

OSS attribution includes source URL, commit or tag, path/symbol, verification date, checked LICENSE/NOTICE, applicability, adaptation and validation. Follow [reference evidence](../04-integrations/REFERENCE-IMPLEMENTATIONS.md) and [Concept §48](../../AGENT-WORKSPACE-CONCEPT.md#48-reusing-code-and-ideas-from-existing-projects). Keep local runtime routing files, credentials and private evidence out of commits and reports. [Routing](MODEL-ROUTING.md) · [handoff](../../HANDOFF.md).
