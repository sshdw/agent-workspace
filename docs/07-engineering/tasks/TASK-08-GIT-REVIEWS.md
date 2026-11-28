# TASK-08-GIT-REVIEWS — Git evidence, reviews and external reconciliation

Status **Draft** · Owner **Participant 2 (Git and review implementer)** · Revision **1** · 2026-11-28  
Stage **8** · [Registry](../TASK-REGISTRY.md) · [Test strategy](../TEST-STRATEGY.md) · [Acceptance matrix](../ACCEPTANCE-CRITERIA.md)

- **Requirements** — REQ-09–11, REQ-12, REQ-14 · [Concept §§21–23, 25–29](../../../AGENT-WORKSPACE-CONCEPT.md) · DEC-009/011 · E2E-10/18
- **Dependencies** — [TASK-06-KNOWLEDGE-ARTIFACTS](TASK-06-KNOWLEDGE-ARTIFACTS.md); [Git integration](../../04-integrations/GIT-INTEGRATION.md), [state machines](../../03-contracts/STATE-MACHINES.md#reviews-and-evidence), [concurrency](../../05-reliability-security/CONCURRENCY-SPEC.md), [recovery](../../05-reliability-security/RECOVERY-SPEC.md).
- **Objective** — Bind tasks and reviews to verified Git/worktree evidence, capture portable recovery patches, and reconcile external Git/provider operations truthfully.
- **Scope** — Local worktree reporting, resource overlap at claim, patch artifact export/import, review gates with versioned evidence, external intent ledger usage for Git actions, optional provider connector callbacks.
- **Non-goals** — Hub-side repository hosting or clone; arbitrary shell on Runner; advertising `scope.enforce` without verified mechanism.
- **Target files** — Planned under the [verified repository layout](../../02-architecture/REPOSITORY-STRUCTURE.md), pending product creation. `crates/domain/src/{git.rs,review.rs,external.rs}`, `crates/application/src/{git.rs,review.rs}`, `crates/persistence/src/{git.rs,review.rs}`, `crates/persistence/migrations/0008_git_reviews.sql`, `crates/hub/src/{git.rs,reviews.rs}`, `crates/hub/tests/git_reviews.rs`, `crates/aw/src/git.rs`, `crates/runner/src/git_capture.rs`.
- **Inputs / outputs** — `reportGitLink`, `verifyGitLink`, `overrideResourceConflict` (domain only), review state transitions, `recordExternalIntent` / `reconcileExternalOperation`, patch upload via TASK-06 artifact paths.
- **References** — Worktree identity patterns from [Git 2.51.0 `read_gitfile`](https://github.com/git/git/blob/v2.51.0/compat/gitaccess.c) (GPL-2.0) — study only; product uses subprocess/`git2` with license review. PoC: [git-worktree verification](../../../verification/git-worktree/README.md). [Reference § Git](../../04-integrations/REFERENCE-IMPLEMENTATIONS.md).
- **Implementation plan** — Implement OQ-003 overlap matrix in domain; CLI worktree verifier; bounded patch exporter/importer with explicit gaps; review binding to evidence revision; connector webhook verification stub with `UNVERIFIED` until live keys.
- **Edge cases** — Same-worktree block vs cross-worktree warning, stale worktree_id, symlink widening, dirty tree partial export, unknown external op after timeout, contradictory PR/CI callbacks, review approved on superseded commit.
- **Tests** — Proposed product commands; `NOT_RUN` in Stage 0. `cargo test --manifest-path crates/hub/Cargo.toml --locked --test git_reviews`; extend [check_worktree.py](../../../verification/git-worktree/check_worktree.py) patterns in product tests. Real Git cases for E2E-06/10/18 on declared OS matrix.
- **Acceptance** — E2E-10 distinguishes reported vs verified links; E2E-18 enforces review gate on current revision; recovery patch round-trip with honest exclusions; overlap policy matches ADR-0004.
- **Review** — Audit override authorization, patch path safety, external `unknown` handling, no Hub filesystem path resolution.
- **Evidence** — Git worktree PoC passed portable patch on recorded environment; provider connectors `NOT_RUN`.
- **Open questions** — Provider API primary sources before compatibility claims. Host attestation mechanisms need explicit evidence per GIT-INTEGRATION §5.