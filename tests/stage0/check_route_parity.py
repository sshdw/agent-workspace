"""P0.3 source inventory. Run with the pinned Stage 0 Python environment.

From the repo root: python -B tests/stage0/check_route_parity.py [--strict]
Default mode checks for drift from the recorded baseline. Strict mode fails
on all missing operations or bindings. Unknown source shapes exit 2.
This checks explicit method/path declarations without starting the Hub.
"""
import argparse
import re

import yaml

from check_contracts import CONTRACTS, ROOT, UniqueKeysLoader

HUB = ROOT / "crates/hub/src"
METHODS = {"get", "put", "post", "delete", "options", "head", "patch", "trace"}
PATH_ITEM_FIELDS = {"summary", "description", "servers", "parameters"}
IDENT = r"[A-Za-z_]\w*"
SYMBOL = rf"{IDENT}(?:::{IDENT})*"
PATH = r"/(?:[A-Za-z0-9_/-]|\{[A-Za-z_]\w*\})*"
FIXTURE_GATE = r'#\[cfg\(all\(feature\s*=\s*"mcp-http-test",\s*debug_assertions\)\)\]'
SERVE_SETUP = re.compile(
    r"Config::Serve\s*\{[^{}]*\}\s*=>\s*\{\s*"
    r"let state\s*=\s*health::new_state\(PostgresReadiness::new\(db\),\s*identity,\s*artifact_root\)\?;\s*"
    r"let app\s*=\s*Router::new\(\)(?P<merges>[^;]*);\s*"
    rf"{FIXTURE_GATE}\s*let app\s*=\s*app\.merge\(mcp::fixture_routes\(state\.clone\(\),\s*listen\)\?\);\s*"
    r"let app\s*=\s*app\.with_state\(state\);\s*let listener\s*=\s*tokio::net::TcpListener::bind\(listen\)"
)
MERGE = re.compile(rf"\.merge\(\s*({IDENT})::({IDENT})\(\)\s*,?\s*\)\s*")
METHOD = re.compile(rf"({IDENT})\(\s*{SYMBOL}\s*,?\s*\)")
ROUTE_START = re.compile(rf'\.route\(\s*"({PATH})"\s*,\s*')
BINDING = re.compile(
    rf'\(\s*"([A-Za-z0-9_.]+)"\s*,\s*"({IDENT})"\s*,\s*'
    rf'(?:"[A-Za-z0-9_.]+"|{SYMBOL})\s*,\s*Operation::{IDENT}\s*,?\s*\)\s*,\s*'
)


def unique_match(pattern, source, label):
    matches = list(re.finditer(pattern, source))
    if len(matches) != 1:
        raise ValueError(f"{label}: expected one recognized declaration, found {len(matches)}")
    return matches[0]


def consume(pattern, source, label):
    """Recognize the entire expression. Unparsed syntax is an explicit error."""
    source = source.lstrip()
    match = pattern.match(source)
    if match is None:
        raise ValueError(f"{label}: unsupported syntax near {source[:80]!r}")
    return match, source[match.end():].lstrip()


def openapi_operations(document):
    operations = {}
    for path, item in document["paths"].items():
        if path.startswith("x-"):
            continue
        if not re.fullmatch(PATH, path):
            raise ValueError(f"OpenAPI: unsupported path {path!r}")
        for method, operation in item.items():
            if method in PATH_ITEM_FIELDS or method.startswith("x-"):
                continue
            if method not in METHODS or not isinstance(operation, dict):
                raise ValueError(f"OpenAPI {path}: unsupported Path Item key {method!r}")
            operation_id = operation.get("operationId")
            if not operation_id or operation_id in operations:
                raise ValueError(f"OpenAPI {method.upper()} {path}: invalid or duplicate operationId")
            operations[operation_id] = (method.upper(), path)
    if not operations:
        raise ValueError("OpenAPI: no operations found")
    return operations


def mounted_builders(source):
    label = "main.rs Config::Serve router"
    setup = unique_match(SERVE_SETUP, source, label)
    unique_match(rf"(?m)^{FIXTURE_GATE}\s*mod mcp;", source, "main.rs fixture module")
    unique_match(r"axum::serve\(listener,\s*app\)", source, "main.rs router passed to serve")
    # All app bindings must be in the recognized setup so later shadows and
    # alternate setup do not silently change the production result.
    if len(re.findall(r"\blet\s+(?:mut\s+)?app\b|\bapp\s*=", source)) != 3:
        raise ValueError(f"{label}: unexpected app binding or reassignment")
    merges = setup["merges"].strip()
    builders = []
    while merges:
        match, merges = consume(MERGE, merges, label)
        module = match[1]
        unique_match(rf"(?m)^mod {module};$", source, f"main.rs module {module}")
        if re.search(rf"(?m)^#\[[^\n]*\]\s*\nmod {module};$", source):
            raise ValueError(f"{label}: attributed module {module}")
        builders.append(match.groups())
    if not builders:
        raise ValueError(f"{label}: no mounted builders")
    return builders


def builder_routes(source, function, label):
    pattern = (
        rf"(?m)^pub fn {function}\(\)\s*->\s*Router<{SYMBOL}>\s*\{{"
        r"(?P<body>[\s\S]*?)^\}"
    )
    builder = unique_match(pattern, source, label)
    if source[:builder.start()].rstrip().endswith("]"):
        raise ValueError(f"{label}: attributed builder")
    _, chain = consume(re.compile(r"Router::new\(\)"), builder["body"], label)
    routes = set()
    while chain:
        route, chain = consume(ROUTE_START, chain, label)
        while True:
            method, chain = consume(METHOD, chain, label)
            if method[1] not in METHODS:
                raise ValueError(f"{label}: unsupported method constructor {method[1]!r}")
            routes.add((method[1].upper(), route[1]))
            if not chain.startswith("."):
                break
            chain = chain[1:].lstrip()
        _, chain = consume(re.compile(r",?\s*\)"), chain, label)
    if not routes:
        raise ValueError(f"{label}: no route declarations found")
    return routes


def fixture_bindings(source):
    label = "mcp.rs fixture OPERATIONS catalog"
    table = unique_match(
        r"(?m)^const OPERATIONS:\s*&\[\(&str,\s*&str,\s*&str,\s*Operation\)\]\s*=\s*&\[(?P<body>[\s\S]*?)^\];",
        source, label,
    )
    unique_match(r"let catalog\s*=\s*OPERATIONS\s*\.iter\(\)", source, label)
    body = table["body"].strip()
    bindings = {}
    while body:
        entry, body = consume(BINDING, body, label)
        tool, operation_id = entry.groups()
        if tool in bindings:
            raise ValueError(f"{label}: duplicate tool {tool}")
        bindings[tool] = operation_id
    if not bindings:
        raise ValueError(f"{label}: no bindings found")
    return bindings


# Baseline missing operations, grouped by the scope of the corresponding
# packages in docs/07-engineering/tasks/. These are trace references, not waivers.
KNOWN_MISSING = {
    "TASK-02-IDENTITY": """
        archiveGroup archiveRepository closeAgentSession connectRepository
        createGroup createServicePrincipal deregisterAgent getAgent getAgentSession
        getProject heartbeatAgentSession listAgentSessions listChildAgents listCredentials
        listGroups listProjectGrants listRepositories revokeServicePrincipal updateAgent
        updateGroup updateMember updateProject
    """,
    "TASK-03-GATEWAY": "invokeRemoteMcp listAudit",
    "TASK-04-COORDINATION": """
        acquireTaskLocks archiveTask blockTask cancelTask failTask listTaskLocks listTaskResults
        reopenTask retryTask unblockTask updateTask
    """,
    "TASK-05-RELIABILITY": """
        ackInboxEvent decideSalvage getAgentControl getMessage getTaskCheckpoint handoffTask
        listAgentControls listDeadLetters listMessages listSubscriptions listTaskCheckpoints
        markInboxDelivered markInboxRead proposeSalvage reconcileTaskRecovery redriveDeadLetter
        reportAgentControl requestAgentControl sendMessage subscribe unsubscribe
    """,
    "TASK-06-KNOWLEDGE-ARTIFACTS": """
        abortArtifactUpload archiveArtifact archiveFolder createFolder getArtifact getArtifactUpload
        listArtifacts listArtifactVersions listFolders listKnowledge listKnowledgeVersions
        updateArtifact updateFolder
    """,
    None: """
        exportAudit getWorkspaceCreationOperation listIntegrations listTimeline registerIntegration
        reportIntegration updateIntegration
    """,
}


def compare(operations, routes, bindings):
    missing_operations = {
        operation_id: route for operation_id, route in operations.items() if route not in routes
    }
    missing_bindings = {
        tool: (operation_id, operations.get(operation_id))
        for tool, operation_id in bindings.items()
        if operations.get(operation_id) not in routes
    }
    return missing_operations, missing_bindings


def read_source(path):
    return path.read_text(encoding="utf-8")


def report(strict):
    operations = openapi_operations(yaml.load(
        read_source(CONTRACTS / "openapi.yaml"), Loader=UniqueKeysLoader,
    ))
    routes = set()
    for module, function in mounted_builders(read_source(HUB / "main.rs")):
        source = read_source(HUB / f"{module}.rs")
        routes.update(builder_routes(source, function, f"{module}.rs::{function}"))
    bindings = fixture_bindings(read_source(HUB / "mcp.rs"))
    missing_operations, missing_bindings = compare(operations, routes, bindings)

    baseline = {
        operation_id: task
        for task, operation_ids in KNOWN_MISSING.items()
        for operation_id in operation_ids.split()
    }
    for operation_id, (method, path) in sorted(missing_operations.items()):
        status = "NEW" if operation_id not in baseline else "KNOWN"
        task = baseline.get(operation_id)
        trace = f" [{task}]" if task else " [task trace unassigned]"
        scope = " [HTTP MCP fixture only]" if (method, path) == ("POST", "/mcp") else ""
        print(f"{status} OpenAPI {method} {path} ({operation_id}){trace}{scope}")
    for tool, (operation_id, route) in sorted(missing_bindings.items()):
        target = " ".join(route) if route else "unknown OpenAPI operationId"
        print(f"NEW MCP fixture binding {tool} -> {operation_id}: {target}")
    stale = baseline.keys() - missing_operations.keys()
    for operation_id in sorted(stale):
        print(f"STALE baseline entry: {operation_id}")

    print(f"OpenAPI operations: {len(operations)}; explicit production routes: {len(routes)}; "
          f"MCP fixture bindings: {len(bindings)}")
    print(f"Missing OpenAPI routes: {len(missing_operations)}; "
          f"MCP fixture bindings without a REST route: {len(missing_bindings)}")
    if strict:
        failed = bool(missing_operations or missing_bindings or stale)
        print(f"Strict parity {'FAIL' if failed else 'PASS'}")
    else:
        unexpected = missing_operations.keys() - baseline.keys()
        failed = bool(unexpected or missing_bindings or stale)
        print(f"Baseline comparison {'FAIL' if failed else 'PASS'}")
    return int(failed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--strict", action="store_true", help="fail on known gaps as well as new gaps")
    args = parser.parse_args()
    print("P0.3 source inspection | explicit method/path declarations only")
    print("MCP scope: code-backed Hub HTTP fixture catalog (mcp-http-test + debug_assertions).")
    print("Runtime mounting, handler behavior (including SSE), and schema-only tools are outside this inventory.")
    try:
        return report(args.strict)
    except (OSError, ValueError, KeyError, TypeError, yaml.YAMLError) as error:
        print(f"UNKNOWN extraction: {error}")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
