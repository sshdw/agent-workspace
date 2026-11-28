# User flows

- Status: draft Stage 0 mapping
- Owner: Product owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept §§5–44](../../AGENT-WORKSPACE-CONCEPT.md), [feature registry](FEATURE-REGISTRY.md)

| Flow | Authorized path | Failure or verification evidence |
| --- | --- | --- |
| Prepare a project | Owner invites a second human, binds an existing project and Git repo, and grants least access. Two people connect independent harnesses. | Expired invite, revoked access and cross-workspace reads fail. E2E-01 and E2E-16. |
| Join and claim | Human registers a scoped worker directly or through an optional Runner. A ready task can be claimed only once. | Unsupported capabilities and unknown quotas leave Basic access usable. Concurrent claim and cyclic graph writes receive explicit failures. E2E-02–05. |
| Coordinate paths | A worker submits intended paths in a verified or advisory worktree context. | Same-worktree overlap blocks or records an audited override. Verified separate worktrees get advisory integration risk. E2E-06. |
| Pause or transfer | Human places a scheduling hold or requests handoff. Incumbent saves a checkpoint and yields through an authorized command. | Hold blocks fresh acquisition. Expired holders cannot write. External process action is separately gated. E2E-07, E2E-08, E2E-22. |
| Resume after disconnect | Client reads relevant inbox and task context and resumes SSE from the last known position. | Duplicates are safe, expired cursors get snapshot recovery, and removed permissions terminate further access. E2E-09, E2E-11, E2E-16, E2E-19. |
| Share and review | Publish a validated artifact, version a note or decision, then request a review for an exact result. | Reject unauthorized download and unsafe payloads. Supersession retains history. Old result approval cannot implicitly approve a changed result. E2E-12–13, E2E-17–18, E2E-24. |
| Handle quota pressure | Show shared pools and source freshness. Checkpoint, handoff, recover or show an explicit blocked reason after exhaustion. | Avoid double counting, preserve unknown and stale states, and require verified provider evidence. E2E-14–15, E2E-25. |
| Resolve an unknown side effect | Human or authorized worker reads canonical intent and external verification before retries. | Never invent success. A missing result or external confirmation remains unknown pending reconciliation. E2E-10. |
| Restore service | Operator restores a coherent database and artifact set, inspects leases, replay, and incomplete recovery before enabling admissions. | Verify history and secrets handling on an isolated deployment. Adapter failures do not disable core use. E2E-19–23. |

[Release gates](RELEASE-SCOPE.md) · [Architecture data flows](../02-architecture/DATA-FLOW.md)
