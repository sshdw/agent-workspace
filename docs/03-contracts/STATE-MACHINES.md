# State machines

Status **Proposed**, Stage 0 Wave 2. The [Concept §§9–15, 18, 21, 24–29, 34, 38](../../AGENT-WORKSPACE-CONCEPT.md) gives the domain model. [Shared wire literals](schemas/common.schema.json), [OpenAPI](openapi.yaml), [permissions](../05-reliability-security/PERMISSIONS.md), [concurrency](../05-reliability-security/CONCURRENCY-SPEC.md) and [recovery](../05-reliability-security/RECOVERY-SPEC.md) implement the same predicates. Tables describe authorized transitions. Unlisted transitions fail with `invalid_transition`.

## Task and attempt

Task state, archival, scheduling hold, routing intent, attempt, resource lock and external process status are separate records. Terminal states preserve history and release exclusive work authority. Every mutation checks exact current authority, dependent state, relevant revisions and required ownership under the workspace clock, and appends durable state/audit changes atomically. Assignment and readiness confer zero exclusivity. Parent edges decompose work and convey no dependency.

| From | Operation or trigger | To | Preconditions and effect |
| --- | --- | --- | --- |
| New | Create | `todo` or `waiting_dependency` | Valid visible DAG references; any required predecessor outside `done` establishes waiting. |
| `todo` / `waiting_dependency` | Reevaluate dependencies | `todo` or `waiting_dependency` | Serialized active dependency references, all of type predecessor requires `done`. Failed/cancelled predecessors need graph change or explicit predecessor recovery. |
| `todo`, `available_for_recovery` | Claim | `claimed` | No hold, valid dependencies, scope, quota policy, required capability and lock set, plus safe package if recovering. Exclusive claim allocates a new attempt, lease and generation in a single commit. Recovery candidate rechecks required evidence access. |
| `claimed` | Start | `working` | Exact live fence, no hold, current context and dependencies. |
| `claimed`, `working` | Block | `blocked` | Current owner records a concrete blocker. Retained lease has a finite existing deadline; explicit release uses the recovery transition below. |
| `blocked` | Unblock | `working` | Authorized owner, exact live fence, no hold, cleared blocker and current dependencies/context. An ended attempt goes through recovery. |
| `working` | Publish result | `working` | Owned fence, no hold, current context and immutable evidence; append immutable result, update current pointer and invalidate older approvals. |
| `working` | Request review | `review` | Current result, no hold, valid context and verified prerequisite links. Worker submission requires valid ownership. Authorized coordinator requests review only of the current committed result and atomically ends execution authority. |
| `review` | Approve named version | `review` | Complete the independent review object and evaluate required checks before any separate completion. |
| `review` | Changes requested or rejected | `todo` or `waiting_dependency` | Eligible reviewer records the verdict and requeues if the policy requires revisions. Renewed execution requires a new claim. |
| `review` or eligible `working` | Complete | `done` | Authority, current result, current context, satisfied acceptance criteria and policy. If review is required, exit must be from `review`. Direct completion requires an explicit policy exception and live ownership. Hold blocks completion. |
| `claimed`, `working`, `blocked` | Owned release/failure, loss or revoke | `worker_lost` or `failed` | Loss, fenced handoff and release enter recovery. A confirmed unsuccessful owned attempt may explicitly fail if policy permits. End ownership and its locks or record bounded quarantine. |
| `claimed`, `working`, `blocked` | Active dependency or scope becomes invalid | `worker_lost` | End ownership in the authorizing transaction and capture recovery. Unknown external effects require safe reconciliation before availability. |
| `worker_lost` | Prepare / reconcile | `available_for_recovery` or `worker_lost` | `reconcileTaskRecovery` uses current authorized evidence and the current recovery revision. Completeness `complete` may become `ready` and `available_for_recovery` when quarantine is safe and no external outcome is unknown. Completeness `partial` may do the same only when project `allow_partial_recovery_restart` is true and restart from the verified base is safe. Completeness `unknown`, unsafe quarantine, or missing required evidence keeps `blocked` and `worker_lost` (`recovery_blocked`). Unknown external effects keep `blocked` (`external_outcome_unknown`). Stale jobs cannot overwrite a newer package or a replacement claim. |
| Eligible nonterminal task | Cancel | `cancelled` | Authorized person with reason. End any active lease and review request; preserve external intent and evidence separately. |
| `failed`, `worker_lost` | Retry | `todo`, `waiting_dependency`, or `available_for_recovery` | Authorized action with reason, readiness recalculation and safe package if needed. Retrying `worker_lost` requires a ready recovery package (no `preparing`/`blocked` packages; otherwise `recovery_blocked`), retires active recovery packages, and clears current result and recovery pointers. A previous lease is permanently ended. |
| `done`, `cancelled` | Reopen | `todo` or `waiting_dependency` | Authorized distinct audited event and reason. Preserve previous attempts, links, verdicts and external effects. |
| Eligible terminal task | Archive | Same state | Record archive timestamp and reason. Only project/retention policy can remove content. No implicit parent completion, merge, deployment, external compensation or destructive rollback. |

### Hold and ownership

- `holdTask` places a scheduling hold on an eligible nonterminal task. It blocks all new assignment and claims, start, unblock, new lock acquisition, canonical result publication, review submission and completion. Existing assignments remain routing intent. Reevaluate state in the same transaction as hold, expiry, cancellation and revocation.
- A `retain` hold fixes the active lease's current expiry as its immutable ceiling. Bounded explicit renew, checkpoint, handoff to a waiting/recovery state and release remain available under the live fence until that deadline. Renew can never increase the ceiling. Expiry/revoke/cancel ends the lease and lock authority as usual. `release_for_recovery` ends any held lease immediately and starts recovery if there was active ownership. Preserve verified held work; no replacement claim occurs until the hold is lifted.
- `resumeTaskScheduling` clears only the hold. Recheck dependencies, blockers, authority and deadlines. A surviving owner can proceed under the same valid fence; an ended lease cannot revive. A previously blocked task still needs an authorized unblock and current context.
- Lease lifecycle is `active → released | expired | revoked`. Each terminal state is immutable. Explicit renewal checks the lease revision, actor and bound session/credential and retains the generation. Presence is independent. Claim uses database time and allocates a new positive task-local generation. Ended generations are invalid for first-time protected writes, including delayed heartbeats. Expiry is effective at the recorded deadline even before the scanner commits the transition.
- Resource locks are advisory or enforced for their explicitly verified scope. Follow the owner ruling that same-worktree overlapping lock requests block or require an audited exception; verified separate worktrees warn even if branch matches. Missing identity cannot establish safe separation. A human administrative lock change requires authorized policy, exact scope and reason; a worker change requires live ownership. Releasing a lock does not change actual external files.
- Recovery packages progress `preparing → ready | blocked`, `blocked → preparing | ready`, `ready → claimed`; close if work is retired or the package is superseded under policy. Completeness `complete | partial | unknown` describes how much evidence is verifiably recoverable. Package status records whether it is safe to proceed. Claim from `available_for_recovery` allocates a new generation.
- A salvage proposal starts `proposed` in quarantine. `decideSalvage` may move it to `accepted` or `rejected` only under the current salvage revision and current recovery revision. Rejection leaves the evidence quarantined. Acceptance may attach verified evidence to the recovery package as a candidate. It never applies a patch, restores the old generation, or overwrites a live replacement. Suspect or unverified evidence stays quarantined and cannot be accepted.

## Reviews and evidence

A review starts `requested`, becomes `completed` when an eligible reviewer submits `approved`, `changes_requested` or `rejected`, or becomes `cancelled` as an unneeded open request. Completed verdicts stay immutable. The `validity` projection becomes `obsolete` when its reviewed result or governing scope/policy is superseded and cannot satisfy the new result. On a release claim there is one exclusive execution attempt; baseline uses reviews independent of an execution lease.

Only an eligible independent reviewer can satisfy a required gate. Confirm reviewer type from authenticated identity and configured policy, not submission fields. Critical changes and architecture decisions require an independent human. A reported test result or asserted Git/CI success is insufficient for a verified check; persist provenance and keep `reported`, `verified`, `not_run`, `failed` and `unknown` distinct.

## Knowledge and context

Knowledge kinds are `note`, `decision`, `research`, `spec`, `known_issue`, `runbook`, `incident`, `review`, `artifact`, and `contract`. Artifact-type Knowledge links to one canonical artifact version. Revisions are immutable content identities. Effective status and currentness are derived from recorded transitions.

| From | To | Authority and effect |
| --- | --- | --- |
| New | `draft` | Publisher creates proposed content/version under workspace/project ACL. |
| `draft` | `proposed` | Publisher names exact version and reason; promotion from supplied shareable notes follows this process. |
| `proposed` | `active` | Authorized approval against exact version. If replacing a current active version, activate the proposed replacement and supersede the old version atomically. |
| `proposed` | `rejected` | Authorized decision and audited reason. A follow-up requires a new draft version. |
| `active` | `superseded` | Authorized replacement with exact linked prior/replacement IDs and revisions plus reason. Preserve source and chronology. |
| Any readable version | New `draft` | Start a revision independently of current approved instructions. |

Prevent supersession cycles and ambiguous current pointers within one Knowledge record. Separate active decisions in conflict remain visible to authorized readers with an explicit conflict; Hub cannot choose a winner on its own. Context serves confirmed current instructions, accessible evidence and required-link disposition. Superseded material is historical. Context token changes require a fresh complete context retrieval before a dependent protected call.

## Presence, controls and external outcomes

- Session presence `online | offline | unknown`, work `idle | working | blocked | waiting | reviewing | unknown`, lifecycle `active | stopped | failed | expired` and availability `available | busy | unavailable | unknown` are independent. A missing heartbeat changes observed presence and can cause lease expiry but cannot prove process death. Children remain durable after finish; end their session/attempts by policy and preserve artifacts, results and lineage.
- Managed control starts `requested`; response may mark `acknowledged`, `confirmed`, `failed` or `unknown` from authenticated evidence. Acknowledgment and confirmed process effect are distinct. Authorized reconciliation can resolve unknown later; a new control action requires a new explicit intent. A hold or local credential revocation proves a Hub state change only. Unsupported or unverified controls, including pause, resume and force-stop (`kill`), return `capability_unsupported` or `capability_unavailable`. Hub never records a fake confirmation. List, get, request and report bind the exact agent, session where established, process-instance UUID and command generation.
- External actions progress `intent → submitted → confirmed | failed | unknown` under explicit permission and durable pre-dispatch intent. Use unknown when evidence cannot establish whether an effect occurred. Reconcile using authorized, independently checkable evidence. Until then no blind re-dispatch, paid workaround, or promise of completed merge/deployment. The Hub's receipt is separate from the external action outcome.
