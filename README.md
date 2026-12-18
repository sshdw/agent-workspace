# Agent Workspace

Agent Workspace is a vendor-neutral design for coordinating people, independent agents, and subprocess workers through a self-hosted Team Hub. The Hub is designed to remain deterministic and available for ordinary coordination without LLM orchestration.

This development branch contains the Rust Hub, CLI, a limited Runner and the React SPA. It is **not a production release**. The [single-host diagnostic](docs/07-engineering/integration-evidence/TASK-10.md) and [local draft builder](deploy/release/README.md) exercise development paths only. See the [release checklist](docs/08-operations/RELEASE-CHECKLIST.md) and [remaining limitations](CHANGELOG.md).

## Start here

- [Normative product and architecture concept](AGENT-WORKSPACE-CONCEPT.md)
- [Approved baseline decisions](DECISION-LOG.md)
- [Documentation index](docs/00-governance/DOC-INDEX.md)
- [Current handoff](HANDOFF.md)
- [Open decisions and release evidence](docs/00-governance/OPEN-QUESTIONS.md)

## Run the Stage 0 checks

From the repository root, install the verification requirements in an isolated Python environment and run the document gate.

```text
python -m pip install -r tests/stage0/requirements.txt
python -B tests/stage0/check_contracts.py
```

The [Stage 0 workflow](.github/workflows/stage-0-contracts.yml) also loads the DDL into a disposable PostgreSQL service and exercises structural constraints. The [dependency PoCs](verification/tech-stack/README.md), [Git PoC](verification/git-worktree/README.md), and [pending product acceptance cases](tests/pending/README.md) report separate evidence.

[Apache-2.0](LICENSE)
