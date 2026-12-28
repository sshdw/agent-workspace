# TASK-12 · Local draft, not a release

Run only in a trusted, clean checkout on a private Linux x86-64 builder
(Python 3.12+, Git, Rust/Cargo 1.97.1, Node 24.16.0, npm 11.13.0). Use
a reviewed SHA and trusted, populated dependency caches. No production
data, credentials, operator keys or external endpoints. The build uses
offline dependency resolution, **not** a sandbox for untrusted source.
From the repository root:

```sh
set -eu
umask 077
out=$(mktemp -d)
sha=$(git rev-parse HEAD)  # compare independently with the PR head first
tool=deploy/release/candidate.py
archive="$out/draft.tar"
python3 -B -m unittest discover -s deploy/release
python3 -B "$tool" build "$sha" "$archive" > "$out/digest"
pin=$(cat "$out/digest")
python3 -B "$tool" verify "$sha" "$archive" --sha256 "$pin"
python3 -B "$tool" inventory "$sha" "$archive" --sha256 "$pin" --evidence "$out/index.json"
python3 -B "$tool" gate "$sha" "$archive" --sha256 "$pin" --evidence "$out/index.json"
```

`build` compiles a fresh tracked snapshot using default Rust features and
the locked workspace, regenerates SPA types, typechecks, runs Vitest and
builds the SPA. It checks the three executables' current negative startup
boundaries: no Hub database, unavailable stdio MCP, unsupported Runner
control. It writes a new, unsigned local tar only after verification.
A retry needs a new destination. Keep its SHA-256 separately; never derive
an expected digest from the archive under inspection.

The tar contains the three binaries, the SPA entry and its JS/CSS, only
the application's migration inputs (1, 7, 8, 9, 10, 11, 12; normalized LF), project license,
changelog and a canonical manifest. No source maps, credentials, configuration
or private reports. `verify` checks byte integrity, canonical inventory and
metadata against the checked-out commit, including Git SQL and lockfiles.
It does not execute archive content, authenticate a builder, or establish
cross-host reproducibility. Neither a digest nor the project license clears
[third-party distribution review](../../docs/02-architecture/TECH-STACK.md#provenance-and-approval-gates).

## Private evidence

`inventory` creates an external index for all [25 E2Es and six focused cases](../../tests/pending/cases.json),
[12 numbered gates](../../docs/08-operations/RELEASE-CHECKLIST.md) and additional
validation, review and recovery requirements. It executes **no** scenarios.
Use a new index for each SHA and archive digest. Leave unrun rows at
`NOT_RUN` or `BLOCKED` with `record_sha256: null`.

For independently collected evidence, set the row's `status` to
`REPORTED_PASS`, `FAIL` or `MOCK` and `record_sha256` to the lowercase
SHA-256 of a redacted UTF-8 JSON record beside the index, named
`<record_sha256>.json`. Include exactly:

- `commit`, `archive_sha256`, `id` (row key), `status` matching the index;
- nonempty `command`, `environment`, `observed` and `reviewer` strings;
- only for reported case passes, `evidence_kind: "real_product"` and
  `assertions` matching every named assertion in that case, all boolean true.
  E2E-25 remains blocked: an ordinary product report cannot satisfy it.

`gate` validates structure and digests, never a claim's truth or a reviewer's
authority. A valid index returns **2** (release blocked); invalid inputs or
failed commands also exit nonzero. Nothing here issues an approval, accepts
a waiver, signs, tags, uploads, migrates production, or deploys.

## Before any cutover

The release owner must resolve [OQ-007](../../docs/00-governance/OPEN-QUESTIONS.md),
all [acceptance gates](../../docs/07-engineering/ACCEPTANCE-CRITERIA.md),
the Task 11 staging evidence, signing policy, exact-SHA CI, independent
human review and release authorization. Archive the prior known-good
manifest and verify a clean restore and rollback before any upgrade.
Never downgrade the schema in place. After a separately authorized
deployment, follow [the runbooks](../../docs/08-operations/RUNBOOKS.md):
check readiness, reconcile external effects and record real smoke evidence.
A hotfix requires a new digest, checks and approvals. On partial rollout
or uncertain state, halt promotion and involve the release owner; follow
[incident response](../../docs/08-operations/INCIDENT-RESPONSE.md) for revocation.
