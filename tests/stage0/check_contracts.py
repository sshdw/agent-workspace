"""Validate Stage 0 contracts independently of the product runtime."""
import json
import re
from pathlib import Path
from urllib.parse import urlsplit

import yaml
from jsonschema import Draft202012Validator
from openapi_spec_validator import validate
from referencing import Registry, Resource

ROOT = Path(__file__).resolve().parents[2]
CONTRACTS = ROOT / "docs" / "03-contracts"


def unique_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"Duplicate mapping key {key!r}")
        result[key] = value
    return result


class UniqueKeysLoader(yaml.SafeLoader):
    def construct_mapping(self, node, deep=False):
        self.flatten_mapping(node)
        return unique_pairs(self.construct_pairs(node, deep=deep))


def check_local_refs(document, source):
    if isinstance(document, dict):
        for key, value in document.items():
            if key != "$ref":
                check_local_refs(value, source)
                continue
            uri = urlsplit(value)
            if uri.scheme or uri.netloc or uri.path.startswith(("/", "\\")):
                raise ValueError(f"{source}: contract reference must be repository-local: {value}")
            if uri.path:
                target = (source.parent / uri.path).resolve()
                if not target.is_relative_to(ROOT) or not target.is_file():
                    raise ValueError(f"{source}: missing in-repository reference: {value}")
    elif isinstance(document, list):
        for value in document:
            check_local_refs(value, source)


def check_wire():
    openapi_file = CONTRACTS / "openapi.yaml"
    specification = yaml.load(openapi_file.read_text(encoding="utf-8"), Loader=UniqueKeysLoader)
    if not specification["openapi"].startswith("3.1."):
        raise ValueError("The REST baseline requires OpenAPI 3.1")
    check_local_refs(specification, openapi_file)
    validate(specification, base_uri=openapi_file.as_uri())
    methods = {"get", "put", "post", "delete", "options", "head", "patch", "trace"}
    operations = [
        operation["operationId"]
        for entry in specification["paths"].values()
        for method, operation in entry.items()
        if method in methods
    ]
    if not operations or len(operations) != len(set(operations)):
        raise ValueError("Expected unique operation IDs for all REST operations")

    schemas = sorted((CONTRACTS / "schemas").rglob("*.json"))
    if not schemas:
        raise ValueError("Expected standalone JSON Schemas")
    for source in schemas:
        schema = json.loads(source.read_text(encoding="utf-8"), object_pairs_hook=unique_pairs)
        check_local_refs(schema, source)
        Draft202012Validator.check_schema(schema)
    print(f"OpenAPI 3.1 verified with {len(operations)} operations; {len(schemas)} JSON Schemas verified")


def check_wire_examples():
    sources = (CONTRACTS / "schemas").rglob("*.json")
    registry = Registry().with_resources(
        (source.as_uri(), Resource.from_contents(json.loads(source.read_text(encoding="utf-8"))))
        for source in sources
    )
    api = (CONTRACTS / "schemas/api.schema.json").as_uri()
    id_value = "00000000-0000-4000-8000-000000000001"
    group = {"group_id": id_value, "name": "Synthetic group", "revision": "1"}
    snapshot = {"ref": {"kind": "group", "id": id_value}, "scope": "visible", "value": group}
    launch = {"action": "launch", "reason": "Synthetic test", "integration_id": id_value}
    binding = {
        "runner_principal_id": id_value,
        "process_instance_id": id_value,
        "command_generation": "1",
    }
    control_ack = {"expected_revision": "1", "state": "acknowledged", "binding": binding}
    manual_quota = {
        "pool_id": id_value,
        "metric": "requests",
        "unit": "count",
        "window": {"kind": "five_hour", "semantics": "unknown", "duration_seconds": 18000, "reset_at": None},
        "observed_at": None,
        "source_kind": "manual",
        "source_ref": "synthetic",
        "confidence": "reported",
        "used": None,
        "limit": None,
        "remaining": None,
        "utilization": None,
        "availability": "unknown",
        "rate_limited": False,
    }
    archived_artifact = {
        "artifact_id": id_value,
        "revision": "2",
        "name": "synthetic.txt",
        "status": "archived",
        "owner": {"principal_id": id_value, "kind": "human"},
        "folder_id": None,
        "project_id": id_value,
    }
    examples = (
        ("SnapshotObject", snapshot, True),
        ("SnapshotObject", {**snapshot, "ref": {"kind": "task", "id": id_value}}, False),
        ("ControlRequest", launch, True),
        ("ControlRequest", {"action": "pause", "reason": "No process target"}, False),
        ("ControlEvidence", control_ack, True),
        ("ControlEvidence", {"expected_revision": "1", "state": "acknowledged"}, False),
        (
            "ControlEvidence",
            {**control_ack, "state": "confirmed", "evidence": [{"kind": "session", "id": id_value}]},
            False,
        ),
        ("ClaimInput", {"expected_revision": "1"}, True),
        ("QuotaObservationInput", manual_quota, True),
        ("QuotaObservationInput", {**manual_quota, "confidence": "verified"}, False),
        ("QuotaObservationInput", {**manual_quota, "availability": "exhausted"}, False),
        ("Artifact", {**archived_artifact, "current_version_id": id_value}, True),
        ("Artifact", archived_artifact, True),
        ("Artifact", {**archived_artifact, "current_version_id": None}, False),
        (
            "AuditRecord",
            {
                "audit_id": id_value,
                "at": "2026-12-27T00:00:00.000000Z",
                "actor": None,
                "action": "lease.expired",
                "result": "succeeded",
                "request_id": None,
            },
            True,
        ),
        (
            "TimelineRecord",
            {
                "timeline_id": id_value,
                "at": "2026-12-27T00:00:00.000000Z",
                "actor": None,
                "action": "lease.expired",
                "result": "succeeded",
                "request_id": None,
            },
            True,
        ),
        (
            "AuditRecord",
            {
                "audit_id": id_value,
                "at": "2026-12-27T00:00:00.000000Z",
                "actor": None,
                "action": "lease.expired",
                "result": "succeeded",
                "request_id": "not-a-uuid",
            },
            False,
        ),
    )
    for model, example, expected in examples:
        validator = Draft202012Validator({"$ref": f"{api}#/$defs/{model}"}, registry=registry)
        if validator.is_valid(example) != expected:
            raise ValueError(f"Unexpected schema outcome for {model}, expected valid={expected}")
    print(f"Verified {len(examples)} synthetic wire examples")


def check_trace():
    concept = (ROOT / "AGENT-WORKSPACE-CONCEPT.md").read_text(encoding="utf-8")
    trace = (ROOT / "docs/00-governance/REQUIREMENT-TRACEABILITY.md").read_text(encoding="utf-8")
    sections = [int(number) for number in re.findall(r"^## (\d+)\.", concept, re.MULTILINE)]
    mapped = [int(number) for number in re.findall(r"^\| (\d+) \|", trace, re.MULTILINE)]
    if sections != list(range(56)) or mapped != sections:
        raise ValueError("Expected exact ordered section coverage from 0 through 55")
    expected = re.findall(r"^\| (E2E-\d+) \|", concept, re.MULTILINE)
    actual = re.findall(r"^\| (E2E-\d+) \|", trace, re.MULTILINE)
    if expected != [f"E2E-{n:02d}" for n in range(1, 26)] or actual != expected:
        raise ValueError("Expected exact coverage of all 25 first-release acceptance IDs")
    print(f"Trace IDs verified: {len(mapped)} sections and {len(actual)} acceptance scenarios")


def check_task_states():
    common = json.loads((CONTRACTS / "schemas/common.schema.json").read_text(encoding="utf-8"))
    sql = (CONTRACTS / "postgresql/schema.sql").read_text(encoding="utf-8")
    concept = (ROOT / "AGENT-WORKSPACE-CONCEPT.md").read_text(encoding="utf-8")
    task_ddl = sql.split("CREATE TABLE aw.tasks (", 1)[1].split("CREATE TABLE aw.", 1)[0]
    persisted = re.search(r"\bstate\s+text\s+NOT NULL CHECK \(state IN \(([^)]+)\)\)", task_ddl)
    if persisted is None:
        raise ValueError("Expected persistent task state constraint")
    task_section = re.split(r"^## 1[34]\. ", concept, flags=re.MULTILINE)[1]
    canonical_states = set(re.findall(r"^\| `([a-z_]+)` \|", task_section, re.MULTILINE))
    wire_states = set(common["$defs"]["TaskState"]["enum"])
    persisted_states = set(re.findall(r"'([a-z_]+)'", persisted.group(1)))
    if wire_states != canonical_states or persisted_states != canonical_states:
        raise ValueError(f"Task state drift: concept {canonical_states}, API {wire_states}, DDL {persisted_states}")
    if "paused" in wire_states:
        raise ValueError("Pause is a scheduling hold maintained outside the task state axis")
    print(f"Task state parity verified across concept, OpenAPI vocabulary and DDL ({len(wire_states)} states)")


def check_pending_inventory():
    trace = (ROOT / "docs/00-governance/REQUIREMENT-TRACEABILITY.md").read_text(encoding="utf-8")
    expected = dict(re.findall(r"^\| (E2E-\d+) \| [^|]+ \| (TASK-[A-Z0-9-]+) \|", trace, re.MULTILINE))
    source = ROOT / "tests/pending/cases.json"
    manifest = json.loads(source.read_text(encoding="utf-8"), object_pairs_hook=unique_pairs)
    if manifest["format"] != 1:
        raise ValueError("Unsupported pending case manifest format")
    case_ids = set()
    actual = {}
    profiles = set()
    for case in manifest["cases"]:
        case_id = case["id"]
        if case_id in case_ids or not case["steps"] or not case["assertions"]:
            raise ValueError(f"Missing steps/assertions or duplicate case {case_id}")
        if len(set(case["assertions"])) != len(case["assertions"]):
            raise ValueError(f"Duplicate pending assertions in {case_id}")
        case_ids.add(case_id)
        profiles.add(case["profile"])
        expected_status = "BLOCKED_OQ_007" if case_id == "E2E-25" else "PENDING_PRODUCT"
        if case["status"] != expected_status:
            raise ValueError(f"Invalid product evidence state for {case_id}")
        if case_id.startswith("E2E-"):
            actual[case_id] = case["task"]
    if len(expected) != 25 or actual != expected:
        raise ValueError("Pending E2E case task ownership differs from the canonical trace")
    if not {"unit", "integration", "contract", "concurrency", "security", "recovery", "provider"} <= profiles:
        raise ValueError("Pending case inventory is missing a required behavior profile")
    print(f"Verified {len(case_ids)} pending case definitions and their declared evidence states")


if __name__ == "__main__":
    check_wire()
    check_wire_examples()
    check_trace()
    check_task_states()
    check_pending_inventory()
