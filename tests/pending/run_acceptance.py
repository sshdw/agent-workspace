"""Dispatch pending acceptance cases to an explicitly configured product driver."""
import argparse
import json
import subprocess
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = Path(__file__).with_name("cases.json")


def execute_case(driver, case, timeout):
    run_id = str(uuid.uuid4())
    request = {"format": 1, "run_id": run_id, "case": case}
    try:
        completed = subprocess.run(
            [str(driver)],
            cwd=ROOT,
            input=json.dumps(request),
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return "FAILED", "driver deadline exceeded"
    except OSError:
        return "FAILED", "driver launch failed"
    except UnicodeError:
        return "FAILED", "driver emitted invalid UTF-8"

    if completed.returncode != 0:
        return "FAILED", f"driver exit {completed.returncode}"
    try:
        result = json.loads(completed.stdout)
    except (json.JSONDecodeError, ValueError):
        return "FAILED", "invalid driver evidence"
    if not isinstance(result, dict):
        return "FAILED", "driver evidence must be an object"
    if result.get("case_id") != case["id"] or result.get("run_id") != run_id:
        return "FAILED", "driver evidence identity mismatch"

    required_kind = "real_provider_integration" if case["profile"] == "provider" else "real_product"
    if result.get("evidence_kind") != required_kind:
        return "FAILED", "driver did not report the required runtime evidence kind"
    assertions = result.get("assertions")
    if not isinstance(assertions, dict) or set(assertions) != set(case["assertions"]):
        return "FAILED", "driver assertions differ from the case contract"
    if not all(value is True for value in assertions.values()):
        return "FAILED", "at least one assertion failed"
    if not isinstance(result.get("evidence_ref"), str) or not result["evidence_ref"].strip():
        return "FAILED", "driver omitted the evidence reference"
    return "DRIVER_REPORTED_PASS", "evidence requires independent verification"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, help="Path to the audited real-product test executable")
    parser.add_argument("--case", action="append", default=[], help="Case ID to run, repeatable")
    parser.add_argument("--include-provider", action="store_true", help="Allow the separately authorized live provider case")
    parser.add_argument("--timeout", type=int, default=120, choices=range(1, 601), metavar="SECONDS")
    args = parser.parse_args()
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    known = {case["id"] for case in manifest["cases"]}
    if set(args.case) - known:
        parser.error("Unknown case ID")
    cases = [case for case in manifest["cases"] if not args.case or case["id"] in args.case]
    driver = args.driver.resolve() if args.driver else None
    if driver is not None and not driver.is_file():
        parser.error("Driver must be a file")

    counts = {"DRIVER_REPORTED_PASS": 0, "FAILED": 0, "NOT_RUN": 0}
    for case in cases:
        if driver is None:
            status, reason = "NOT_RUN", "no real product driver configured"
        elif case["profile"] == "provider" and not args.include_provider:
            status, reason = "NOT_RUN", "OQ-007 live provider evidence requires explicit authorization"
        else:
            status, reason = execute_case(driver, case, args.timeout)
        counts[status] += 1
        print(f'{case["id"]} {status} - {reason}')

    print(
        f'Product driver-reported passes {counts["DRIVER_REPORTED_PASS"]}, '
        f'failures {counts["FAILED"]}, NOT_RUN {counts["NOT_RUN"]}.'
    )
    return int(counts["FAILED"] > 0)


if __name__ == "__main__":
    raise SystemExit(main())
