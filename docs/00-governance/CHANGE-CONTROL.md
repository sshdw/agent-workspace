# Change control

- Status: draft Stage 0 workflow
- Owner: Product owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept §§45–49 and 52](../../AGENT-WORKSPACE-CONCEPT.md), [AGENTS.md](../../AGENTS.md)

Record a proposed change with the affected requirement, approved baseline, triggering evidence, alternatives, security and compatibility impact, migration and rollback plan, and acceptance tests. Use a numbered ADR for a technical decision and the root decision log for supersession references. Retain historical versions. Implementation tasks, generated schemas, examples, fixtures and consumers change together when a contract changes.

| Change | Acceptance |
| --- | --- |
| Editorial change | A reviewer verifies that meaning and stable IDs are preserved. |
| Contract or architecture change within delegated Stage 0 scope | Document decisions and trade-offs, execute applicable validation and obtain independent review. Mark proposal, approval and runtime evidence separately. |
| Scope change, DEC divergence or security-boundary relaxation | Escalate to the owner and stop only the affected work until approval. |
| New compatibility claim | Verify the exact client version, operating mode, platform and permission boundary. Record primary sources and runnable evidence. |

A failing gate or disputed requirement stays visible in the registry. Review artifacts use complete diff evidence with generated noise excluded from manual review and pinned versions separately verified. Publication uses the owner-approved batch schedule.
