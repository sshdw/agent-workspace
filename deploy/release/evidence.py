"""An offline, non-authoritative index of external, candidate-bound reports."""

from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[2]
PENDING = json.loads((ROOT / "tests/pending/cases.json").read_bytes())["cases"]
CASES = {case["id"]: case["assertions"] for case in PENDING}
CHECKS = [f"CHECK-{n:02d}" for n in range(1, 13)]
OTHER = ("OQ-007", "TASK-11", "PRODUCT-CI", "CONTRACTS", "MIGRATION", "PROPERTY",
         "STATE-MACHINE", "FAILURE-INJECTION", "LOAD", "SOAK", "COVERAGE", "PERFORMANCE",
         "CRITICAL-DEFECTS", "INSTALL", "UPGRADE", "ROLLBACK", "PRIOR-MANIFEST",
         "RESTORE", "INDEPENDENT-REVIEW", "HUMAN-APPROVAL", "TAG-CI", "POST-DEPLOY")
# Not changeable by an operator-supplied file. A new policy requires a reviewed change.
BLOCKED = {"OQ-007", "E2E-25", "CHECK-02", "CHECK-03", "CHECK-12", "TAG-CI", "POST-DEPLOY"}


def inventory(commit, checksum):
    ids = {f"E2E-{i:02d}" for i in range(1, 26)}
    if len(PENDING) != len(CASES) or {key for key in CASES if key.startswith("E2E-")} != ids:
        raise ValueError("case contract drift")
    return {
        "commit": commit, "archive_sha256": checksum,
        "rows": {key: {"status": "BLOCKED" if key in BLOCKED else "NOT_RUN",
                       "record_sha256": None} for key in (*CASES, *CHECKS, *OTHER)},
    }


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate field")
    return result


def report(template, index, read):
    supplied = json.loads(read(index, 128 * 1024), object_pairs_hook=unique)
    expected = template["rows"]
    rows = supplied.pop("rows")
    identity = {key: template[key] for key in ("commit", "archive_sha256")}
    if supplied != identity or not isinstance(rows, dict) or rows.keys() != expected.keys():
        raise ValueError("inventory mismatch")

    counts = Counter()
    for key, original in expected.items():
        row = rows[key]
        if not isinstance(row, dict) or row.keys() != original.keys():
            raise ValueError("unexpected row")
        status, digest = row["status"], row["record_sha256"]
        if key in BLOCKED and row != original:
            raise ValueError("blocked gate cannot be overridden")
        if status in ("BLOCKED", "NOT_RUN") and digest is None:
            counts[status] += 1
            continue
        if status not in ("REPORTED_PASS", "FAIL", "MOCK") or not re.fullmatch("[0-9a-f]{64}", digest):
            raise ValueError("expected a digest-bound report")
        # Never follow a path/URL supplied by an evidence record. Never execute its command.
        data = read(index.parent / f"{digest}.json", 64 * 1024)
        if sha256(data).hexdigest() != digest:
            raise ValueError("report digest mismatch")
        record = json.loads(data, object_pairs_hook=unique)
        for field in ("command", "environment", "observed", "reviewer"):
            value = record.pop(field)
            if not isinstance(value, str) or not value.strip():
                raise ValueError("incomplete report")
        if key in CASES and status == "REPORTED_PASS":
            assertions = record.pop("assertions")
            if (record.pop("evidence_kind") != "real_product" or not isinstance(assertions, dict)
                    or assertions.keys() != set(CASES[key])
                    or not all(value is True for value in assertions.values())):
                raise ValueError("invalid case report")
        if record != {**identity, "id": key, "status": status}:
            raise ValueError("report mismatch")
        counts[status] += 1

    print("Unverified report inventory:", dict(counts))
    print("Release BLOCKED: OQ-007 open, E2E-25 blocked. No signing or approval authority.")
