"""P0.3 source inventory. Run with the pinned Stage 0 Python environment.

From the repo root: python -B tests/stage0/check_route_parity.py [--strict]
Default mode checks for drift from the recorded baseline. Strict mode fails
on all missing operations or bindings. Undocumented production routes fail
in both modes. Unknown source shapes exit 2.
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
    if not isinstance(document, dict):
        raise ValueError("OpenAPI: expected a document mapping")
    paths = document.get("paths")
    if not isinstance(paths, dict):
        raise ValueError("OpenAPI: expected a paths mapping")
    operations = {}
    for path, item in paths.items():
        if not isinstance(path, str):
            raise ValueError(f"OpenAPI: unsupported path {path!r}")
        if path.startswith("x-"):
            continue
        if not re.fullmatch(PATH, path):
            raise ValueError(f"OpenAPI: unsupported path {path!r}")
        if not isinstance(item, dict):
            raise ValueError(f"OpenAPI {path}: expected a Path Item mapping")
        for method, operation in item.items():
            if not isinstance(method, str):
                raise ValueError(f"OpenAPI {path}: unsupported Path Item key {method!r}")
            if method in PATH_ITEM_FIELDS or method.startswith("x-"):
                continue
            if method not in METHODS or not isinstance(operation, dict):
                raise ValueError(f"OpenAPI {path}: unsupported Path Item key {method!r}")
            operation_id = operation.get("operationId")
            if not isinstance(operation_id, str) or not operation_id.strip() or operation_id in operations:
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


# P0.3 baseline keyed by the exact OpenAPI operation ID, HTTP method and path.
# TASK-* IDs refer to docs/07-engineering/tasks. P1.5, P1.9, and P3.1 refer to
# the release execution plan (P3.1 is WS3-P1). None indicates an owner assignment
# is still required for the contracted route.
KNOWN_MISSING = {
    ("abortArtifactUpload", "POST", "/v1/workspaces/{workspace_id}/artifact-uploads/{upload_id}/abort"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("ackInboxEvent", "POST", "/v1/workspaces/{workspace_id}/inbox/{inbox_item_id}/ack"): 'TASK-05-RELIABILITY',
    ("acquireTaskLocks", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/resource-locks"): 'TASK-04-COORDINATION',
    ("archiveArtifact", "POST", "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}/archive"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("archiveFolder", "POST", "/v1/workspaces/{workspace_id}/folders/{folder_id}/archive"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("archiveGroup", "POST", "/v1/workspaces/{workspace_id}/groups/{group_id}/archive"): 'TASK-02-IDENTITY',
    ("archiveRepository", "POST", "/v1/workspaces/{workspace_id}/projects/{project_id}/repositories/{repository_id}/archive"): 'TASK-02-IDENTITY',
    ("archiveTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/archive"): 'TASK-04-COORDINATION',
    ("blockTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/block"): 'TASK-04-COORDINATION',
    ("cancelTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/cancel"): 'TASK-04-COORDINATION',
    ("closeAgentSession", "POST", "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions/{session_id}/close"): 'TASK-02-IDENTITY',
    ("connectRepository", "POST", "/v1/workspaces/{workspace_id}/projects/{project_id}/repositories"): 'TASK-02-IDENTITY',
    ("createFolder", "POST", "/v1/workspaces/{workspace_id}/folders"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("createGroup", "POST", "/v1/workspaces/{workspace_id}/groups"): 'TASK-02-IDENTITY',
    ("createServicePrincipal", "POST", "/v1/workspaces/{workspace_id}/service-principals"): 'TASK-02-IDENTITY',
    ("decideSalvage", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery/{recovery_id}/salvage/{salvage_id}/decide"): 'TASK-05-RELIABILITY',
    ("deregisterAgent", "POST", "/v1/workspaces/{workspace_id}/agents/{agent_id}/deregister"): 'TASK-02-IDENTITY',
    ("exportAudit", "GET", "/v1/workspaces/{workspace_id}/audit/export"): 'P1.5',
    ("failTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/fail"): 'TASK-04-COORDINATION',
    ("getAgent", "GET", "/v1/workspaces/{workspace_id}/agents/{agent_id}"): 'TASK-02-IDENTITY',
    ("getAgentControl", "GET", "/v1/workspaces/{workspace_id}/agents/{agent_id}/controls/{control_id}"): 'TASK-05-RELIABILITY',
    ("getAgentSession", "GET", "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions/{session_id}"): 'TASK-02-IDENTITY',
    ("getArtifact", "GET", "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("getArtifactUpload", "GET", "/v1/workspaces/{workspace_id}/artifact-uploads/{upload_id}"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("getMessage", "GET", "/v1/workspaces/{workspace_id}/messages/{message_id}"): 'TASK-05-RELIABILITY',
    ("getProject", "GET", "/v1/workspaces/{workspace_id}/projects/{project_id}"): 'TASK-02-IDENTITY',
    ("getTaskCheckpoint", "GET", "/v1/workspaces/{workspace_id}/tasks/{task_id}/checkpoints/{checkpoint_id}"): 'TASK-05-RELIABILITY',
    ("getWorkspaceCreationOperation", "GET", "/v1/workspace-creation-operations/{operation_id}"): 'P1.9',
    ("handoffTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/handoff"): 'TASK-05-RELIABILITY',
    ("heartbeatAgentSession", "POST", "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions/{session_id}/heartbeat"): 'TASK-02-IDENTITY',
    ("invokeRemoteMcp", "POST", "/mcp"): 'TASK-03-GATEWAY',
    ("listAgentControls", "GET", "/v1/workspaces/{workspace_id}/agents/{agent_id}/controls"): 'TASK-05-RELIABILITY',
    ("listAgentSessions", "GET", "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions"): 'TASK-02-IDENTITY',
    ("listArtifactVersions", "GET", "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}/versions"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("listArtifacts", "GET", "/v1/workspaces/{workspace_id}/artifacts"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("listAudit", "GET", "/v1/workspaces/{workspace_id}/audit"): 'TASK-03-GATEWAY',
    ("listChildAgents", "GET", "/v1/workspaces/{workspace_id}/agents/{agent_id}/children"): 'TASK-02-IDENTITY',
    ("listCredentials", "GET", "/v1/workspaces/{workspace_id}/credentials"): 'TASK-02-IDENTITY',
    ("listDeadLetters", "GET", "/v1/workspaces/{workspace_id}/events/dead-letters"): 'TASK-05-RELIABILITY',
    ("listFolders", "GET", "/v1/workspaces/{workspace_id}/folders"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("listGroups", "GET", "/v1/workspaces/{workspace_id}/groups"): 'TASK-02-IDENTITY',
    ("listIntegrations", "GET", "/v1/workspaces/{workspace_id}/integrations"): 'P1.5',
    ("listKnowledge", "GET", "/v1/workspaces/{workspace_id}/knowledge"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("listKnowledgeVersions", "GET", "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/versions"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("listMessages", "GET", "/v1/workspaces/{workspace_id}/messages"): 'TASK-05-RELIABILITY',
    ("listProjectGrants", "GET", "/v1/workspaces/{workspace_id}/projects/{project_id}/grants"): 'TASK-02-IDENTITY',
    ("listRepositories", "GET", "/v1/workspaces/{workspace_id}/projects/{project_id}/repositories"): 'TASK-02-IDENTITY',
    ("listSubscriptions", "GET", "/v1/workspaces/{workspace_id}/subscriptions"): 'TASK-05-RELIABILITY',
    ("listTaskCheckpoints", "GET", "/v1/workspaces/{workspace_id}/tasks/{task_id}/checkpoints"): 'TASK-05-RELIABILITY',
    ("listTaskLocks", "GET", "/v1/workspaces/{workspace_id}/tasks/{task_id}/resource-locks"): 'TASK-04-COORDINATION',
    ("listTaskResults", "GET", "/v1/workspaces/{workspace_id}/tasks/{task_id}/results"): 'TASK-04-COORDINATION',
    ("listTimeline", "GET", "/v1/workspaces/{workspace_id}/timeline"): 'P1.5',
    ("markInboxDelivered", "POST", "/v1/workspaces/{workspace_id}/inbox/{inbox_item_id}/delivered"): 'TASK-05-RELIABILITY',
    ("markInboxRead", "POST", "/v1/workspaces/{workspace_id}/inbox/{inbox_item_id}/read"): 'TASK-05-RELIABILITY',
    ("proposeSalvage", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery/{recovery_id}/salvage"): 'TASK-05-RELIABILITY',
    ("reconcileTaskRecovery", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery/{recovery_id}/reconcile"): 'TASK-05-RELIABILITY',
    ("redriveDeadLetter", "POST", "/v1/workspaces/{workspace_id}/events/dead-letters/{dead_letter_id}/redrive"): 'TASK-05-RELIABILITY',
    ("registerIntegration", "POST", "/v1/workspaces/{workspace_id}/integrations"): 'P3.1',
    ("reopenTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/reopen"): 'TASK-04-COORDINATION',
    ("reportAgentControl", "POST", "/v1/workspaces/{workspace_id}/agents/{agent_id}/controls/{control_id}/report"): 'TASK-05-RELIABILITY',
    ("reportIntegration", "POST", "/v1/workspaces/{workspace_id}/integrations/{integration_id}/report"): 'P3.1',
    ("requestAgentControl", "POST", "/v1/workspaces/{workspace_id}/agents/{agent_id}/controls"): 'TASK-05-RELIABILITY',
    ("retryTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/retry"): 'TASK-04-COORDINATION',
    ("revokeServicePrincipal", "POST", "/v1/workspaces/{workspace_id}/service-principals/{principal_id}/revoke"): 'TASK-02-IDENTITY',
    ("sendMessage", "POST", "/v1/workspaces/{workspace_id}/messages"): 'TASK-05-RELIABILITY',
    ("subscribe", "POST", "/v1/workspaces/{workspace_id}/subscriptions"): 'TASK-05-RELIABILITY',
    ("unblockTask", "POST", "/v1/workspaces/{workspace_id}/tasks/{task_id}/unblock"): 'TASK-04-COORDINATION',
    ("unsubscribe", "POST", "/v1/workspaces/{workspace_id}/subscriptions/{subscription_id}/revoke"): 'TASK-05-RELIABILITY',
    ("updateAgent", "PATCH", "/v1/workspaces/{workspace_id}/agents/{agent_id}"): 'TASK-02-IDENTITY',
    ("updateArtifact", "PATCH", "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("updateFolder", "PATCH", "/v1/workspaces/{workspace_id}/folders/{folder_id}"): 'TASK-06-KNOWLEDGE-ARTIFACTS',
    ("updateGroup", "PATCH", "/v1/workspaces/{workspace_id}/groups/{group_id}"): 'TASK-02-IDENTITY',
    ("updateIntegration", "PATCH", "/v1/workspaces/{workspace_id}/integrations/{integration_id}"): 'P3.1',
    ("updateMember", "PATCH", "/v1/workspaces/{workspace_id}/members/{membership_id}"): 'TASK-02-IDENTITY',
    ("updateProject", "PATCH", "/v1/workspaces/{workspace_id}/projects/{project_id}"): 'TASK-02-IDENTITY',
    ("updateTask", "PATCH", "/v1/workspaces/{workspace_id}/tasks/{task_id}"): 'TASK-04-COORDINATION',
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
    undocumented_routes = routes.difference(operations.values())
    return missing_operations, missing_bindings, undocumented_routes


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
    return report_comparison(operations, routes, bindings, strict)


def report_comparison(operations, routes, bindings, strict):
    missing_operations, missing_bindings, undocumented_routes = compare(operations, routes, bindings)
    gaps = {
        (operation_id, method, path)
        for operation_id, (method, path) in missing_operations.items()
    }
    unexpected = gaps - KNOWN_MISSING.keys()
    for operation_id, method, path in sorted(gaps):
        gap = (operation_id, method, path)
        status = "NEW" if gap in unexpected else "KNOWN"
        trace = ""
        if gap in KNOWN_MISSING:
            task = KNOWN_MISSING[gap]
            trace = f" [{task}]" if task else " [BLOCKED: owner must assign a backend task]"
        scope = " [HTTP MCP fixture only]" if (method, path) == ("POST", "/mcp") else ""
        print(f"{status} OpenAPI {method} {path} ({operation_id}){trace}{scope}")
    for method, path in sorted(undocumented_routes):
        print(f"NEW undocumented production route: {method} {path}")
    for tool, (operation_id, route) in sorted(missing_bindings.items()):
        target = " ".join(route) if route else "unknown OpenAPI operationId"
        print(f"NEW MCP fixture binding {tool} -> {operation_id}: {target}")
    stale = KNOWN_MISSING.keys() - gaps
    for operation_id, method, path in sorted(stale):
        print(f"STALE baseline entry: {method} {path} ({operation_id})")

    print(f"OpenAPI operations: {len(operations)}; explicit production routes: {len(routes)}; "
          f"MCP fixture bindings: {len(bindings)}")
    print(f"Missing OpenAPI routes: {len(missing_operations)}; "
          f"MCP fixture bindings without a REST route: {len(missing_bindings)}; "
          f"Undocumented production routes: {len(undocumented_routes)}")
    failed = bool(unexpected or missing_bindings or stale or undocumented_routes)
    if strict:
        failed = failed or bool(missing_operations)
        print(f"Strict parity {'FAIL' if failed else 'PASS'}")
    else:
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
