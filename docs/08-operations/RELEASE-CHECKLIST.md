# Release checklist

Status **Proposed** · Owner **Product owner with Participant 1** · Revision **1** · 2026-11-28  
Requirements [Concept §§44, 50](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-002](../../DECISION-LOG.md), [release scope](../01-product/RELEASE-SCOPE.md), [acceptance criteria](../07-engineering/ACCEPTANCE-CRITERIA.md), [review gates](../07-engineering/REVIEW-GATES.md)

Distinguish **Stage 0 implementation readiness** (contracts, task packages, executable validators) from **v1.0 production readiness** (observed product behavior). This checklist governs the latter. Stage 0 completion does not imply production release approval.

## Pre-release gates

| # | Gate | Evidence owner | Stage 0 / product state |
| --- | --- | --- | --- |
| 1 | All TASK-01–TASK-12 packages `done` with independent review | Engineering leads | Packages draft at Stage 0 |
| 2 | E2E-01–E2E-25 executed per [pending manifest](../../tests/pending/cases.json) | Per-case owner in [requirement trace](../00-governance/REQUIREMENT-TRACEABILITY.md) | `Pending product execution` (E2E-25 blocked by OQ-007) |
| 3 | **OQ-007** — supported live quota windows for promised adapters | Provider evidence owner; TASK-07 for Hub path | **Antigravity CLI 1.5.19: `OBSERVED` both windows via live `/usage` (2026-11-28).** Claude Code `NOT_RUN`. Hub adapter + E2E-25 still **blocked**. Codex App Server non-production |
| 4 | PostgreSQL 18.7 migration and schema on production topology | TASK-01 | CI Ubuntu smoke only so far |
| 5 | Isolated timed backup/restore drill with measured RPO/RTO | TASK-11 | Contract `UNVERIFIED` |
| 6 | Threat-model negative tests (authz, SSRF, XSS, tenant isolation) | TASK-11 | Specified; `NOT_RUN` |
| 7 | Two independent client harnesses for E2E-01 | TASK-10 | `NOT_RUN` |
| 8 | OpenAPI, events, MCP, CLI parity on domain layer | TASK-03 | Stage 0 contracts |
| 9 | Human UI visual acceptance per [VISUAL-ACCEPTANCE-CRITERIA.md](../06-frontend/VISUAL-ACCEPTANCE-CRITERIA.md) | TASK-09 | Spec only |
| 10 | Dependency and license review for distribution | Architecture owner | Wave 1 evidence |
| 11 | Known limitations documented in release notes | Product owner | Changelog + open questions |
| 12 | Owner sign-off on scope vs [RELEASE-SCOPE.md](../01-product/RELEASE-SCOPE.md) | Product owner | Required for tag |

## OQ-007 release impact (explicit)

v1.0 **must not** claim verified provider quota integration for any window lacking supported live evidence. Fixtures may demonstrate format handling and honest `unknown`/`stale` degradation. **E2E-25** remains **blocked** until a DEC-003-approved adapter records reproducible, redacted probe output in [PROVIDER-COMPATIBILITY.md](../04-integrations/PROVIDER-COMPATIBILITY.md) and [USAGE-QUOTA-SPEC.md](../04-integrations/USAGE-QUOTA-SPEC.md). Owner disposition required to narrow promised windows.

## Executable commands before tag

Run on the release candidate SHA (product repo):

- `cargo fmt`, `clippy`, `test --workspace` per [TEST-STRATEGY.md](../07-engineering/TEST-STRATEGY.md)
- SPA typecheck, build, tests
- `python tests/stage0/check_contracts.py` (contract drift guard; still required on doc releases)
- Staging deploy per [DEPLOYMENT.md](DEPLOYMENT.md)
- Load/soak subset per [SLO-CAPACITY.md](SLO-CAPACITY.md)

Record exact commands, versions, and outcomes in TASK-12 evidence.

## Rollback readiness

- Prior production manifest archived
- Restore drill within last quarter successful
- Incident commander and owner contact current

## Stage 0 implementation readiness (separate)

Stage 0 is complete when Wave 5 independent audit passes, Stage 0 CI is green on the readiness branch, and TASK-01–TASK-12 **draft packages** plus `docs/08-operations/*` are indexed and traced. That milestone enables product implementation; it is **not** a production release.