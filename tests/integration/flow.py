"""TASK-10 local diagnostics, not a real-product acceptance driver.

The Rust fixture provides a fresh Hub and bootstrap input on stdin. Never print
request/response bodies, credential-bearing commands, CSRF tokens or cookies.
"""
import datetime as dt
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import uuid


READ = ["workspace.read", "tasks.read"]
WORK = READ + ["tasks.update", "tasks.claim", "tasks.result", "operations.read"]
OWNER = "owner@example.test"
PEER = "member@example.test"


def key():
    return str(uuid.uuid4())


class DiagnosticFailure(Exception):
    """Public, non-sensitive description of the failed invariant."""


def check(condition, stage):
    if not condition:
        raise DiagnosticFailure(stage)


class Client:
    def __init__(self, cfg):
        self.cfg = cfg
        self.headers = {"X-AW-Version": "1.0"}
        self.workspace = None

    def request(self, path, body=None, *, status=200, operation=None, replay=False, accept=None):
        headers = dict(self.headers)
        if operation:
            headers["Idempotency-Key"] = operation
        if accept:
            headers["Accept"] = accept
        if body is not None:
            headers["Content-Type"] = "application/json"
        conn = http.client.HTTPConnection("127.0.0.1", self.cfg["port"], timeout=30)
        try:
            conn.request("POST" if body is not None else "GET", path,
                         json.dumps(body) if body is not None else None, headers)
            res = conn.getresponse()
            data = res.read()
            check(res.status == status, f"HTTP {path.split('?')[0].split('/')[-1]}: expected {status}, got {res.status}")
            if status == 404:
                return None
            check(res.headers.get_content_type() == "application/json", "expected JSON")
            if replay:
                check(res.getheader("Idempotent-Replay") == "true", "missing replay header")
            response = json.loads(data)
            if res.getheader("Set-Cookie"):
                self.headers["Cookie"] = res.getheader("Set-Cookie").split(";", 1)[0]
                self.headers["X-AW-CSRF"] = response["identity"]["csrf_token"]
            return response
        finally:
            conn.close()

    def cli(self, *args, exit_code=0):
        token = self.headers["Authorization"].removeprefix("Bearer ")
        cmd = [self.cfg["aw"], *args, "--workspace", self.workspace, "--json",
               "--base", f"http://127.0.0.1:{self.cfg['port']}"]
        result = subprocess.run(cmd, env=dict(os.environ, AW_HUB_BEARER=token),
                                capture_output=True, stdin=subprocess.DEVNULL, timeout=45)
        check(token.encode() not in result.stdout + result.stderr, "credential in CLI output")
        check(result.returncode == exit_code, f"CLI {args[0]} exit {result.returncode}, expected {exit_code}")
        check(not (result.stdout if exit_code else result.stderr), "unexpected second CLI stream")
        return json.loads(result.stderr if exit_code else result.stdout)


def worker(account, workspace, name, scopes):
    prefix = f"/v1/workspaces/{workspace}"
    expiry = dt.datetime.now(dt.timezone.utc) + dt.timedelta(hours=1)
    agent = account.request(prefix + "/agents", {"display_name": name}, status=201)["agent_id"]
    issued = account.request(prefix + "/credentials", {
        "principal_id": agent, "authority": {"scopes": ["agents.session", *scopes]},
        "expires_at": expiry.strftime("%Y-%m-%dT%H:%M:%S.000000Z")
    }, status=201)
    client = Client(account.cfg)
    client.workspace = workspace
    client.headers["Authorization"] = "Bearer " + issued["token"]
    negotiation = {"client_kind": "cli", "client_version": "0.1.0",
                   "versions": ["1.0"], "capabilities": WORK}
    negotiated = client.request(prefix + "/negotiate", negotiation)
    check(negotiated["selected_version"] == "1.0" and negotiated == client.cli("negotiate"),
          "REST/CLI negotiation agreement")
    for feature in WORK:
        entry = negotiated["capabilities"][feature]
        check(entry["status"] == "available" and entry["permitted"] is (feature in scopes),
              "negotiated permission mismatch: " + feature)
    # Reuse the quota test's fixture probe, not an approved production capability.
    quota_probe = "provider.quota.live"
    report = client.request(prefix + "/negotiate", {
        **negotiation, "capabilities": ["lifecycle.stop", quota_probe, "events.receive"]
    })["capabilities"]
    for feature in ("lifecycle.stop", "events.receive"):
        check(report[feature]["status"] == "unsupported" and report[feature]["permitted"] is False,
              "unavailable capability: " + feature)
    quota = report[quota_probe]
    reason = quota.get("reason")
    check(quota["status"] == "unknown" and quota["permitted"] is False
          and isinstance(reason, str) and "OQ-007" in reason,
          "live quota fixture probe must remain unknown, not permitted and blocked by OQ-007")
    session = client.request(prefix + f"/agents/{agent}/sessions",
                             {"negotiation": negotiation}, status=201)
    check(session["agent_id"] == agent and session["lifecycle"] == "active" and
          session["capabilities"]["selected_version"] == "1.0", "bound session")
    return client, agent, session["session_id"]


def seed_review(owner, path):
    task = owner.request(path)
    return owner.request(path + "/reviews", {
        "expected_revision": task["revision"], "result_id": task["result_id"],
        "context_version": owner.request(path + "/context")["context_version"],
        "criteria_ids": ["check.sample"],
    }, status=201, operation=key())


def check_pages(owner, reader, tasks, task, review):
    """Check real authorization, general (not ready-only) listing and continuation."""
    tid = task["task_id"]
    reviews = tasks + "/" + tid + "/reviews"
    page = reader.request(reviews)
    check(page["next_cursor"] is None and len(page["items"]) == 1, "single review page")
    item = page["items"][0]
    check(item["review_id"] == review["review_id"] and item["task_id"] == tid
          and item["result_id"] == review["result_id"] and item["criteria_ids"] == ["check.sample"]
          and item["status"] == "requested" and item["validity"] == "current"
          and item["requested_by"] is None, "reader review summary")
    filtered = reader.request(tasks + "?project_id=" + task["project_id"] + "&status=review")
    check([t["task_id"] for t in filtered["items"]] == [tid] and filtered["next_cursor"] is None,
          "review task missing from authorized filtered list")
    check(not reader.request(tasks + "?status=todo")["items"], "wrong task status")
    for bad in ("?limit=0", "?limit=201", "?sort=unknown", "?limit=1&limit=2"):
        owner.request(tasks + bad, status=400)
    owner.request(reviews + "?limit=201", status=400)

    other = owner.request(tasks, {
        "project_id": task["project_id"], "title": "Higher priority", "description": "Check order.",
        "priority": 1, "acceptance_criteria": ["Check page boundary"]
    }, status=201, operation=key())
    first = owner.request(tasks + "?limit=1")
    check([row["task_id"] for row in first["items"]] == [other["task_id"]], "priority order")
    check(owner.request(tasks + "?sort=oldest")["items"][0]["task_id"] == tid, "oldest order")
    cursor = first["next_cursor"]
    suffix = "?limit=1&page_cursor=" + cursor
    second = owner.request(tasks + suffix)
    check([row["task_id"] for row in second["items"]] == [tid] and second["next_cursor"] is None,
          "task page boundary")
    owner.request(tasks + suffix + "&sort=oldest", status=400)
    owner.request(tasks + suffix + "x", status=400)
    reader.request(tasks + suffix, status=400)
    owner.request(reviews + suffix, status=400)
    other_review = seed_review(owner, tasks + "/" + tid)
    first = owner.request(reviews + "?limit=1")
    second = owner.request(reviews + "?limit=1&page_cursor=" + first["next_cursor"])
    check([row["review_id"] for row in first["items"] + second["items"]] ==
          sorted([review["review_id"], other_review["review_id"]])
          and second["next_cursor"] is None, "review page boundary")
    # Legal REST pages can exceed the isolated MCP envelope size.
    criteria = [f"{n}: " + "x" * 14000 for n in range(26)]
    for n in range(3):
        owner.request(tasks, {
            "project_id": task["project_id"], "title": f"Page sample {n}",
            "description": "Large collection read.", "priority": 2,
            "acceptance_criteria": criteria,
        }, status=201, operation=key())
    large = reader.request(tasks + "?limit=200")
    check(len(large["items"]) == 5 and large["next_cursor"] is None and
          all(row["acceptance_criteria"] == criteria for row in large["items"][:3]),
          "multi-frame task page lost data")
    print("Task/review GET: project and agent scope, filters, bound and multi-frame pages: PASS")


def run(cfg):
    password = secrets.token_hex(24)
    owner, member = Client(cfg), Client(cfg)
    for user in (owner, member):
        user.headers["Origin"] = cfg["origin"]
    enrollment = owner.request("/v1/auth/bootstrap", {
        "setup_secret": cfg["setup"], "email": OWNER, "password": password,
        "display_name": "Coordinator", "workspace_name": "Integration"
    }, status=201)
    workspace = enrollment["workspace"]["workspace_id"]
    base = f"/v1/workspaces/{workspace}"
    invite = owner.request(base + "/invitations", {"email": PEER, "role": "member"}, status=201)
    peer = member.request("/v1/auth/invitations/accept", {
        "invite_secret": invite["invite_secret"], "email": PEER,
        "password": secrets.token_hex(24), "display_name": "Observer"
    })
    check(peer["identity"]["principal_id"] != enrollment["identity"]["principal_id"], "separate users")
    project = owner.request(base + "/projects", {"name": "Diagnostic", "review_policy": {}}, status=201)
    writer, actor, session = worker(owner, workspace, "Worker", WORK)
    reader, observer, peer_session = worker(member, workspace, "Reader", READ)
    check(actor != observer and session != peer_session, "distinct sessions")
    print("Registration, two scoped sessions and REST/CLI negotiation: PASS")

    task = owner.request(base + "/tasks", {
        "project_id": project["project_id"], "title": "Integration sample",
        "description": "Publish one diagnostic result.", "priority": 0,
        "acceptance_criteria": ["Peer can read the published summary"]
    }, status=201, operation=key())
    tid = task["task_id"]
    path = base + "/tasks/" + tid
    cli_task = ["--task", tid]
    reader.request(path, status=404)  # The restricted project is initially hidden.
    tasks = base + "/tasks"
    check(reader.request(tasks) == {"items": [], "next_cursor": None}, "hidden task in collection")
    reader.request(tasks + "?project_id=" + project["project_id"], status=404)
    reader.request(path + "/reviews", status=404)
    granted = owner.request(base + f"/projects/{project['project_id']}/grants", {
        "principal_id": peer["identity"]["principal_id"], "authority": {"scopes": ["tasks.read"]}
    }, status=201)
    check(granted["authority"]["scopes"] == ["tasks.read"], "peer grant")
    reader.request(tasks + "?agent_id=" + actor, status=404)
    owner.request(tasks + "?agent_id=" + observer, status=404)
    check(not owner.request(tasks + "?agent_id=" + actor)["items"], "owned agent assignment filter")
    check(not reader.request(tasks + "?agent_id=" + observer)["items"], "self assignment filter")
    before = reader.request(path)
    check(before == reader.cli("tasks", "get", *cli_task) and before["status"] == "todo", "initial task")
    denied = reader.request(path + "/claim", {
        "expected_revision": before["revision"], "session_id": peer_session
    }, operation=key(), status=403)
    cli_denied = reader.cli("tasks", "claim", *cli_task, "--revision", before["revision"],
                            "--session", peer_session, "--idempotency-key", key(), exit_code=3)
    check(denied["error"]["code"] == cli_denied["error"]["code"] == "permission_denied",
          "forbidden claim did not agree")
    check(reader.request(path) == before, "denied claim changed task")
    print("Reader claim: REST 403 / CLI exit 3; unchanged task: PASS")

    events = base + "/events"
    projection = "?projection=task&task_id=" + tid
    cursor = owner.request(events + "/snapshot" + projection)["resume_cursor"]

    def context():
        api = writer.request(path + "/context")
        cli = writer.cli("tasks", "context", *cli_task)
        check(api["complete"] and api["items"] and cli["context_version"] == api["context_version"]
              and cli["items"] == api["items"], "context parity")
        return api["context_version"]

    context()
    claim_key = key()
    claim = writer.cli("tasks", "claim", *cli_task, "--session", session,
                       "--revision", before["revision"], "--idempotency-key", claim_key)
    replay = writer.request(path + "/claim", {
        "session_id": session, "expected_revision": before["revision"]
    }, operation=claim_key, replay=True)
    lease = claim["lease"]
    check(replay == claim and lease["owner"]["principal_id"] == actor
          and lease["session_id"] == session and claim["task"]["status"] == "claimed", "claim replay")

    fence = {k: lease[k] for k in ("lease_id", "attempt_id", "generation")}
    flags = [*cli_task, "--lease", fence["lease_id"], "--attempt", fence["attempt_id"],
             "--generation", fence["generation"]]
    rev = claim["task"]["revision"]
    token = context()
    start_key = key()
    started = writer.request(path + "/start", {
        "ownership": fence, "expected_revision": rev, "context_version": token
    }, operation=start_key)
    repeated = writer.cli("tasks", "start", *flags, "--revision", rev,
                          "--context-version", token, "--idempotency-key", start_key)
    check(started["status"] == "working" and started == repeated, "start replay")

    publish_key = key()
    summary = "Shared result"
    token = context()
    published = writer.cli("tasks", "result", *flags, "--revision", started["revision"],
                           "--summary", summary, "--context-version", token,
                           "--idempotency-key", publish_key)
    replay = writer.request(path + "/results", {
        "ownership": fence, "expected_revision": started["revision"],
        "context_version": token, "summary": summary
    }, status=201, operation=publish_key, replay=True)
    check(published == replay and published["attempt_id"] == fence["attempt_id"], "immutable result replay")
    result_id = published["result_id"]
    result_path = path + "/results/" + result_id
    result = owner.request(result_path)
    check(result["task_id"] == tid and result["summary"] == summary
          and result["attempt_id"] == fence["attempt_id"] and result["author"]["principal_id"] == actor
          and result["result_id"] == result_id and result["revision"] == "1", "result identity")
    check(reader.request(result_path) == member.request(result_path) == result ==
          reader.cli("tasks", "result-get", *cli_task, "--result", result_id), "peer result readback")
    check(reader.cli("tasks", "get", *cli_task) == owner.request(path), "peer task view")
    print("Context, claim, start, publish, retry and independent result readback: PASS")

    poll = events + projection + "&cursor="
    batch = owner.request(poll + cursor, accept="text/event-stream")
    check(batch["delivery"] == "bounded_poll" and batch["live"] is False, "bounded JSON only")
    seen = [ev["event_id"] for ev in batch["events"]]
    check(seen and len(seen) == len(set(seen)) and
          any(ev["type"] == "task.changed" and ev["operation_id"] == publish_key
              for ev in batch["events"]), "task events missing or duplicated")
    replayed = owner.request(poll + cursor)
    check(seen == [ev["event_id"] for ev in replayed["events"]], "cursor replay")
    check(not owner.request(poll + batch["resume_cursor"])["events"], "resume duplicated work")
    print("JSON event replay and resume: PASS; live SSE unavailable")

    writer.request("/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
                   status=404, accept="application/json, text/event-stream")
    check(owner.request(base + "/inbox") == {"items": [], "next_cursor": None},
          "new workspace owner inbox must be empty")
    check(reader.request(base + "/inbox", status=403)["error"]["code"] == "permission_denied",
          "read-only bearer without inbox.read cannot list deliveries")
    print("Default HTTP MCP unavailable (404); authorized empty inbox and denied bearer: PASS")
    review = seed_review(owner, path)
    ambiguous = Client(cfg)
    ambiguous.headers.update(Cookie=owner.headers["Cookie"], Authorization=reader.headers["Authorization"])
    for target in (tasks, path + "/reviews"):
        denied = ambiguous.request(target, status=401)
        check(denied["error"]["code"] == "invalid_credential", "ambiguous collection credentials")
    if cfg["spa"]:
        # Isolated Python does not add this script directory to sys.path.
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        from spa import inspect_spa
        inspect_spa(cfg, OWNER, password, workspace, tid, review["review_id"])
    else:
        print("SPA: NOT_RUN (optional --spa)")
    check_pages(owner, reader, tasks, task, review)
    print("E2E-01/21/23: NOT_RUN by this single-host diagnostic")


if __name__ == "__main__":
    try:
        run(json.load(sys.stdin))
    except Exception as error:
        # Only our own fixed diagnostic messages are safe to log.
        reason = str(error) if type(error) is DiagnosticFailure else type(error).__name__
        print(f"TASK-10 failed: {reason}", flush=True)
        sys.exit(1)
