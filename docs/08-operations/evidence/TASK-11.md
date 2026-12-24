# TASK-11 | Development restore rehearsal

**Historical boundary — not candidate evidence.** This record is bound to PR #19 fixture baseline `5782e62264d333bc01ae7c02fc7c0690f08ba9a6`; observations must not be carried forward as evidence for a later candidate without a fresh authorized run.

**2026-12-17 · Critical · REQ-09, REQ-11, REQ-16 · E2E-20 NOT_RUN.** This is
preparation against the reviewed TASK-10 fixture on PR #19,
`5782e62264d333bc01ae7c02fc7c0690f08ba9a6`, not a production gate. Use the
draft PR head for the launcher. No production, customer or provider data.

## Reproduce from the repository root

Use a private non-root Linux environment, trusted tools on PATH and loopback access.
The run used Debian 13 x86-64, Python 3.12.16 (standard library), Cargo/Rust
1.97.1 (locked, debug profile with debug information disabled), PostgreSQL 18.7
including the server, `initdb`, `pg_ctl`, `createdb`, `psql`, `pg_dump` and
`pg_restore`. Install the pinned Stage 0 dependencies separately for the last check.

```sh
python3 -B -m unittest discover -s tests/security -v
python3 -B deploy/staging/run.py
python3 -B tests/pending/run_acceptance.py --case E2E-20
python -B tests/stage0/check_contracts.py
```

All four exited 0. Eight harness tests exercised target rejection without echoing
arguments, exact help, error redaction, singleton JSON despite subprocess output,
missing/corrupt/linked bytes, sample calculation and failed reads. Inventory:
0 passes, 1 NOT_RUN. Contract check: 176 operations, four schemas, 11 examples,
56 sections, 25 scenarios, 11 states and 31 pending definitions. Product CI does
not execute this separate rehearsal. Keep temporary files and raw logs private.

## What the launcher measured

The launcher builds the normal Hub, not the MCP fixture. It accepts no destination,
backup input or credentials. It captures the utility output across cluster setup,
startup and shutdown; normal stdout is a single JSON document. Two sequential
loopback clusters use TASK-10-style isolation, separate temporary directories
and fresh migration, runtime and read-only capture identities. The
first Hub creates synthetic users, a restricted task and a 30-byte published artifact.
The owner reads the task, its redacted list projection and the original bytes.
The other member sees an empty list and HTTP 404 for the task and download.
Both accounts log out **before** capture. The source Hub stops before any copy.
The fixture rejects active web sessions, API tokens, leases, jobs and external
operations. It captures a custom-format dump and just the verified blob in memory.

After source shutdown the launcher restores into a new cluster and empty CAS root.
It re-runs the normal migration check, compares ten nonempty table fingerprints
(including migrations, memberships, task, receipts, audit, outbox and artifact
references), checks the artifact length and digest, starts a fresh Hub, checks
liveness and readiness, verifies that logged-out sessions still return 401,
and checks new logins with a changed incarnation and the same read boundaries.
Unexpected responses or mismatches fail the run. This tests prior logout, **not**
automatic revocation on restore.

| One synthetic run | Observed |
| --- | --- |
| Capture, including row checks | 321.050 ms; 309,503 dump bytes |
| New cluster initialization through restored readback | 8,318.246 ms |
| First authenticated detail / list GET | 11.835 / 15.086 ms |
| Warm detail GET, 10 calls | p50 8.802 ms, p95 113.975 ms |
| Warm list GET, 10 calls | p50 17.672 ms, p95 27.230 ms |
| Warm total | 201.743 ms; 20 reads, 0 errors |

Seed 11 shuffles the warm route order; IDs and credentials are random. Two
threads share one actor and issue separate loopback connections. Timings use
a monotonic clock and include decoding and assertions. Nearest-rank p95 here
is the maximum. This is not a five-minute rollup, capacity claim or SLO pass.

## What still blocks the operations sign-off

| Gate | Status and required evidence |
| --- | --- |
| TASK-10, isolated staging | BLOCKED: Participant 1 acceptance and [approved topology](../DEPLOYMENT.md), TLS/private ingress, distinct secrets and operator manifest. |
| [Load and soak](../SLO-CAPACITY.md) | NOT_RUN: approve exact tools, profiles and limits first. Measure mixed writes, fairness, queue/stream pressure, resources and backup under writers. |
| [Security](../../05-reliability-security/THREAT-MODEL.md) and [observability](../OBSERVABILITY.md) | NOT_RUN on staging: threat-model matrix, rate and isolation checks, alert routing, cardinality and redaction, independent security review. |
| [Restore](../../05-reliability-security/BACKUP-RESTORE.md), rollback | E2E-20 NOT_RUN. No durable barrier or holds, sealed encrypted generation, key recovery, live lease/session/cursor invalidation, external reconciliation, independent readiness or operator cutover. Repeat against the declared topology with a rollback manifest. |
| RPO / RTO | UNVERIFIED. No incident, measured loss window or independently confirmed recovery. Timings above cannot validate 24 h / 4 h planning bounds. Operations owner and independent human review required. |

No task promotion, waiver, deployment or release authorization follows from this run.
