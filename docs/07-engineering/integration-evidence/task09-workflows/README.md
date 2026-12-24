# TASK-09 workflows and release readiness

**Historical boundary — not candidate evidence.** This record is bound to PR #26 baseline `2ef085fc6c8d47d5959c869df179e8d8c59cc6fb`; observations must not be carried forward as evidence for a later candidate without a fresh authorized run.

Preparation only. This draft is based on PR #26 at
`2ef085fc6c8d47d5959c869df179e8d8c59cc6fb`. The draft PR identifies its
published commit and tree, exact artifact and CI, and independent review.
No merge, tag, production deployment, or release authorization is implied.

## Scoped changes and engineering evidence

| Workflow | Verified scope | Boundary |
|---|---|---|
| Task creation | Explicit current workspace-visible project; accessible validated form; one authoritative create receipt and canonical task readback. Draft navigation guard keeps or discards an unsent draft. | Restricted-project write eligibility is not inferred from read access. Server permissions are authoritative. No guessed capabilities or automatic retries. |
| Request review | Ordinary coordinator action against an immutable current result and exact task revision/context. Verify the authorized current response; preserve an unresolved opaque operation key across same-tab reloads, read-only reconciliation, no second POST on unknown. | Not reviewer assignment, verdict submission, approval, completion, or promotion. Browser principal binding and full verdict currentness/receipt behavior require separate verification. |
| Recovery | Approved task-scoped, signed and fenced GET list; project/actor authorization, stored state/completeness/cause and safe known missing evidence. | Legacy detail may contain fields whose separate authorization is not yet proven; panels do not auto-open it. Reconciliation, salvage and external control are not implemented or accepted here. |

Independent synthetic observations during development: actual Chromium + Hub +
PostgreSQL baseline #26 lacked interactive create/request-review, and the
recovery list returned 404 although a normal checkpoint/release generated a
real package with blocked status and unknown completeness. Individual code
snapshots demonstrated task POST 201/GET 200/one persisted row, ordinary
request-review POST 201 and an independent reviewer reading the requested row,
and real PostgreSQL recovery-list 200. See the enclosing PR for the rerun
and receipts tied to its exact published commit. Older runs are not substituted
for exact-head acceptance. No real identities, credentials, database dumps or
private network addresses are included in this record.

## Mandatory scenarios

Default for an unevidenced full release gate: PENDING, even if tests or a
narrow browser/HTTP engineering slice passed. The
[case manifest](../../../../tests/pending/cases.json), acceptance criteria
and release checklist remain authoritative.

| Gate | Release status | Evidence boundary or missing prerequisite |
|---|---|---|
| E2E-01 — independent harnesses | BLOCKED / NOT_RUN | Participant 1 must confirm two independent participants, machines, supported client versions/modes and one approved Git project on a common Hub. |
| E2E-02 — runnerless worker | PENDING | No complete independent scenario bound to this artifact. |
| E2E-03 — unsupported capabilities | PENDING | Scoped UI alternatives are not complete product acceptance. |
| E2E-04 — task claim race | PENDING | Local integration/CI are not the complete scenario. |
| E2E-05 — graph edit race | PENDING | No exact artifact acceptance receipt. |
| E2E-06 — overlapping resources | PENDING | No exact artifact acceptance receipt. |
| E2E-07 — stale worker | PENDING | Scoped Recovery and fencing evidence only. |
| E2E-08 — recovery with/without patch | PENDING | Summary read only; no salvage/reconcile workflow accepted. |
| E2E-09 — lost successful mutation | PENDING | Scoped synthetic UI receipt/duplicate checks only. |
| E2E-10 — uncertain external effect | PENDING | No actual external operation/reconciliation or provider action. |
| E2E-11 — replay/resync | PENDING | Bounded JSON polling observed on #26, not SSE or complete replay acceptance here. |
| E2E-12 — child lineage | PENDING | No complete artifact-bound acceptance. |
| E2E-13 — decision supersession | PENDING | No complete artifact-bound acceptance. |
| E2E-14 — share quota windows | PENDING | Regression tests are not provider acceptance. |
| E2E-15 — verified exhaustion | PENDING | No verified live-provider exhaustion. |
| E2E-16 — revoked/foreign access | PENDING | Scoped browser revocation and fenced backend tests are not full cross-component acceptance. |
| E2E-17 — inert supplied text | PENDING | No complete exact-head acceptance evidence. |
| E2E-18 — approval/result revision | PENDING | Request action only; no independent verdict or task completion exercised. |
| E2E-19 — restart Hub in-flight | PENDING | Disposable local restart/rebuild not formal end-to-end acceptance. |
| E2E-20 — coherent restore | BLOCKED / NOT_RUN on staging | #26 local clean restore is not named staging, rollback or RPO/RTO proof. |
| E2E-21 — AI off | BLOCKED / NOT_RUN | Actual human/direct-worker audited workflow, independently proven model and orchestration denial, same window; single-host model-free smoke is not this. |
| E2E-22 — hold vs control | PENDING | Scoped scheduling hold evidence does not establish real external process control. |
| E2E-23 — adapter isolation | BLOCKED / NOT_RUN | Named supported real adapter, enabled runtime registry, authorized fail/disable/restore and separate active direct/peer clients. |
| E2E-24 — artifact safety | PENDING | Scoped tests not a complete accepted scenario. |
| E2E-25 — live quota adapter | BLOCKED_OQ_007 | Product-owner source/mode decision, eligible consenting tester, both real windows, protected Hub intake + UI provenance and second participant unknown. |

### Other hard gates

- TASK-09: full visual, accessible keyboard/native zoom and spoken screen-reader
  acceptance on the final artifact still needs an independent human and owner.
  Timeline remains blocked: the audit response requires original request UUID
  and existing history does not preserve it. Decide propagation/storage for new
  actions and behavior for legacy rows; neither a made-up ID nor empty 200 is
  acceptable. Old Git-links projections and complete Inbox/Recovery workflows
  are separate residual scopes; a successful summary does not imply writes.
- TASK-10: the three blocked E2Es listed above have no observed real harness
  transport. Prior single-host loopback REST / CLI-to-REST, bounded JSON
  `live=false`, are useful diagnostics but not a two-participant gate.
- TASK-11: named team-controlled, isolated staging host, private TLS ingress,
  PG18.7 + CAS, authorized operator with separate migration/runtime/restore roles,
  clean alternate restore target, prior rollback manifest and disposable scoped
  data are needed. No verified staging target was available. Local #26 package
  was built twice byte-identically and locally installed/restored on distinct
  PG/CAS; local timings are not measured staging RPO ≤24 h / RTO ≤4 h.
- TASK-12: release owner, independent Critical human and scope/visual approvals,
  all required E2Es, exact CI and immutable accepted version/tree/artifact,
  signing/distribution and checked rollback remain required. The canonical
  preparation artifact is unsigned **0.1.0** with no tag; **v1.0.0** is a possible
  future owner-set release version, not a label for draft bytes.
- OQ-007: [governed open question](../../../00-governance/OPEN-QUESTIONS.md#L83-L97).
  Historical Windows Antigravity CLI 1.5.19 Google sign-in print /usage exposed
  Five Hour and Weekly remaining percentages and resets, not absolute counts.
  The documented 1.5.22+ Google sign-in JSON command is a source proposal,
  not an approved product adapter. Product owner must choose an eligible
  tester/account/mode and approved intake or propose formal scope change.
  No live account access or quota claim.

## Independent human handoff

1. Check the exact PR head, tree, archive SHA-256 and hosted CI; inspect the
   real author/coordinator/reviewer/viewer permissions on disposable Hub/PG.
2. Personally try normal task create, one authoritative readback, keyboard+
   zoom and draft Keep/Discard/Back; confirm no stale task/project/result
   display after a known denial and no duplicate mutation.
3. Personally check Request review targets the current immutable result,
   separated requester/author/viewer, unknown outcome does not resend, and
   no UI pretends to assign a reviewer or submit a verdict.
4. Open a real released task's authorized Recovery summary; verify status
   and completeness independently and no unsupported action. Judge actual
   spoken assistive-technology output, focus, contrast, and native zoom.
5. Record the exact SHA-bound approval for the stated scope (not merge or
   release authorization), then select the remaining accountable operators
   for staging, adapter/provider evidence and the full E2E plan.

A future candidate-to-main proposal should use the exact accepted tree and
authorized merge strategy, verify resulting main/tree and post-merge CI, then
explicitly authorize tag/version and publish the matching signed artifact.
Rollback requires a trusted prior manifest and compatible schema or an
approved isolated restore/roll-forward; never an unreviewed in-place downgrade.
