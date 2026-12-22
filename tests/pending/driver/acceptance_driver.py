"""Format 1 acceptance driver scaffold for audited, explicitly registered cases."""

import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Dict, Tuple

MANIFEST = Path(__file__).resolve().parents[1] / "cases.json"


@dataclass(frozen=True)
class CaseRequest:
    case_id: str
    run_id: str
    task: str
    profile: str
    assertion_names: Tuple[str, ...]


@dataclass(frozen=True)
class Observation:
    evidence_ref: str
    assertions: Dict[str, bool]


class DriverError(Exception):
    """An error safe to report without printing request or runtime data."""


# Register only audited implementations by exact manifest case ID.
CASE_HANDLERS: Dict[str, Callable[[CaseRequest], Observation]] = {}


def unique_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise DriverError("duplicate JSON member")
        obj[key] = value
    return obj


def read_request(payload, manifest):
    if (not isinstance(payload, dict)
            or set(payload) != {"format", "run_id", "case"}
            or type(payload["format"]) is not int
            or payload["format"] != 1):
        raise DriverError("invalid format 1 request")

    run_id = payload["run_id"]
    case = payload["case"]
    if (not isinstance(run_id, str) or not run_id.strip()
            or not isinstance(case, dict) or not isinstance(case.get("id"), str)):
        raise DriverError("invalid run or case identity")

    canonical = manifest.get(case["id"])
    if canonical is None or case != canonical:
        raise DriverError("case does not match the local manifest")

    return CaseRequest(
        case_id=canonical["id"],
        run_id=run_id,
        task=canonical["task"],
        profile=canonical["profile"],
        assertion_names=tuple(canonical["assertions"]),
    )


def evidence_response(request, observation):
    if not isinstance(observation, Observation):
        raise DriverError("handler did not return an observation")
    ref = observation.evidence_ref
    if not isinstance(ref, str) or not ref.strip():
        raise DriverError("handler omitted the evidence reference")
    assertions = observation.assertions
    if (not isinstance(assertions, dict)
            or set(assertions) != set(request.assertion_names)
            or any(type(value) is not bool for value in assertions.values())):
        raise DriverError("observation does not match the assertion contract")

    return {
        "case_id": request.case_id,
        "run_id": request.run_id,
        "evidence_kind": (
            "real_provider_integration" if request.profile == "provider" else "real_product"
        ),
        "evidence_ref": ref,
        "assertions": assertions,
    }


def dispatch(request):
    handler = CASE_HANDLERS.get(request.case_id)
    if handler is None:
        raise DriverError("case has no registered acceptance handler")
    try:
        observation = handler(request)
    except Exception:
        # Runtime exceptions can contain private inputs or product data.
        raise DriverError("acceptance handler failed") from None
    return evidence_response(request, observation)


def main():
    try:
        inventory = json.loads(MANIFEST.read_text(encoding="utf-8"), object_pairs_hook=unique_object)
        manifest = {case["id"]: case for case in inventory["cases"]}
        payload = json.load(sys.stdin, object_pairs_hook=unique_object)
        request = read_request(payload, manifest)
        reply = dispatch(request)
    except DriverError as error:
        print(error, file=sys.stderr)
        return 1
    except Exception:
        print("could not process acceptance request", file=sys.stderr)
        return 1

    print(json.dumps(reply))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
