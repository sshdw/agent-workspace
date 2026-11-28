# TASK-12-RELEASE — Versioning, distribution and release execution

Status **Draft** · Owner **Participant 1 (release manager)** · Revision **1** · 2026-11-28  
Stage **12** · [Registry](../TASK-REGISTRY.md) · [Test strategy](../TEST-STRATEGY.md) · [Acceptance matrix](../ACCEPTANCE-CRITERIA.md)

- **Requirements** — REQ-16–17 · [Concept §§44, 50, 53–55](../../../AGENT-WORKSPACE-CONCEPT.md) · DEC-002 · E2E-01–25 aggregate
- **Dependencies** — [TASK-11-PRODUCTION-VALIDATION](TASK-11-PRODUCTION-VALIDATION.md); [release checklist](../../08-operations/RELEASE-CHECKLIST.md), [release scope](../../01-product/RELEASE-SCOPE.md), [CHANGELOG](../../../CHANGELOG.md), [open questions](../../00-governance/OPEN-QUESTIONS.md) (OQ-007).
- **Objective** — Produce an immutable v1.0 release artifact set, documented limitations, and owner-approved tag only when all mandatory gates pass or are explicitly waived.
- **Scope** — Semver tagging, release notes, binary and SPA bundle publication, migration bundle verification, compatibility matrix update, post-release smoke, rollback manifest archive.
- **Non-goals** — Waiving OQ-007 silently; shipping with blocked E2E-25 while claiming full quota integration; force-publishing without CI green.
- **Target files** — `CHANGELOG.md`, `README.md`, `docs/01-product/RELEASE-SCOPE.md` (status update), `deploy/release/**`, `.github/workflows/release.yml`, signed attestation artifacts per owner policy (TBD), compatibility matrix in PROVIDER-COMPATIBILITY.md.
- **Inputs / outputs** — Release manifest (digests, schema version, git tag), owner approval record, known limitations section including **live quota evidence gap** until OQ-007 closes.
- **References** — Apache-2.0 [LICENSE](../../../LICENSE); dependency notices from TECH-STACK provenance section.
- **Implementation plan** — Aggregate TASK-11 evidence; walk RELEASE-CHECKLIST; freeze dependencies; build release artifacts; run post-release smoke; publish notes distinguishing mandatory vs optional scope.
- **Edge cases** — Hotfix branch, partial rollback, compatibility matrix entry without real version check (forbidden), emergency revoke after tag.
- **Tests** — Re-run full product CI on tag SHA; `python tests/stage0/check_contracts.py` on release branch; post-deploy smoke script. `NOT_RUN` at Stage 0.
- **Acceptance** — Owner sign-off; all non-waived checklist rows green. **Open OQ-007 blocks v1.0 tag** per [ACCEPTANCE-CRITERIA.md](../ACCEPTANCE-CRITERIA.md) unless the owner approves an explicit binding scope reduction. Release notes must document any quota limitation; notes alone do not close OQ-007. E2E trace updated in REQUIREMENT-TRACEABILITY.
- **Review** — Independent reviewer on release diff; no author self-approval.
- **Evidence** — Stage 0 produces checklist and package only; release execution `NOT_RUN`.
- **Open questions** — **OQ-007** — release must state Antigravity CLI and Claude Code telemetry `NOT_RUN` and Codex App Server non-production status until owner supplies live evidence or approves scope change.