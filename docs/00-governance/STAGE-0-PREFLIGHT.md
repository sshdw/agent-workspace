# Stage 0 preflight evidence

- Owner: Stage 0 Orchestrator
- Status: draft
- Revision: 1
- Date: 2026-11-27
- Requirements: [Concept Revision 2](../../AGENT-WORKSPACE-CONCEPT.md) §§46, 49–50 and 52. Related decisions: [DEC-001, DEC-006 and DEC-007](../../DECISION-LOG.md).

Checked on 2026-11-27 in the Windows checkout. These versions are observations from one environment. The supported toolchain is subject to TBD-01.

| Check | Observed result |
| --- | --- |
| `git --version`, `gh --version` | Git 2.55.0.windows.3 and GitHub CLI 2.101.0 |
| `rustc --version`, `cargo --version` | Both 1.97.1 |
| `node --version`, `npm --version`, `pnpm --version` | 24.16.0, 11.13.0, and 11.25.0 |
| PowerShell `$PSVersionTable.PSVersion.ToString()` | PowerShell 7.6.9 and Windows PowerShell 5.1.26100.10068 |
| `Get-Command docker,psql` | Neither executable was found on PATH. |
| `gh auth status --hostname github.com`, `gh api user --jq .login` | Authentication succeeded, the active identity was confirmed through the API, and the scope list included `repo` and `workflow`. |
| `Invoke-WebRequest -Uri 'https://api.github.com/'` and live web search | HTTP 200 from the shell. The separate search returned official GitHub and PostgreSQL documentation. |
| Workspace permissions | The environment reported unrestricted filesystem and network access. Local Git initialization and file writes in the workspace succeeded. |
| Codex routing | Requested orchestrator settings were `gpt-6.2-sol` and `medium`. The current chat metadata did not expose the effective values. Status: UNVERIFIED. |
| Skill files | `review-agent`, `openai-docs`, `ui-ux-pro-max`, `web-design-guidelines`, and `emil-design-eng` were found. Wave 0 used the review skill. |

The PowerShell command `Get-Service | Where-Object Name -Match 'postgres|docker'` completed successfully and returned zero matching services.

## Approved PostgreSQL verification environment for TBD-02

The owner approved an isolated PostgreSQL service container on Ubuntu GitHub Actions on 2026-11-27, scoped to verification PoCs and executable Stage 0 contract and CI checks without product code. Select the exact server version and image digest during stack research. A successful run must exercise the actual database with separate connections for concurrency assertions. Record the CI run, input revision, server version, and test outcomes.

The PoC should cover concurrent claims, cycle rejection, fencing and lease expiry, commit/rollback visibility of domain changes and outbox rows, reconnect/replay, and recovery after a database restart. The migration and restore gate should apply the agreed schema and verify a restore into an empty target. See [GitHub Actions PostgreSQL service containers](https://docs.github.com/en/actions/tutorials/use-containerized-services/create-postgresql-service-containers) and the [PostgreSQL regression testing documentation](https://www.postgresql.org/docs/current/regress-run.html).

Database tests and provider compatibility PoCs are NOT_RUN. Wave 0 has no approved schema, database test suite, provisioned test service, or provider PoC. The external compatibility matrix and product acceptance remain unverified.
