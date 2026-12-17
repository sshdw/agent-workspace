"""TASK-11 Linux development rehearsal. No remote target or acceptance mode."""
from contextlib import contextmanager
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import platform
import re
import secrets
import select
import socket
import subprocess
import sys
import tempfile
from time import perf_counter_ns
from urllib.parse import urlsplit
from uuid import UUID, uuid4

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests/load"))
from aw_profile import elapsed_ms, profile

USER = "aw_foundation_admin"
DATABASE = "aw_foundation_test"
OWNER = "owner@example.test"
MEMBER = "member@example.test"
ORIGIN = "http://127.0.0.1:43210"
BLOB = b"TASK-11 synthetic artifact v1\n"
DIGEST = sha256(BLOB).hexdigest()
ENV = {k: os.environ[k] for k in ("PATH", "LD_LIBRARY_PATH") if k in os.environ}
USAGE = "Usage: python3 -B deploy/staging/run.py [--help]"


def require(condition, invariant):
    if not condition:
        raise RuntimeError(invariant)


def command(args, *, env, data=None, timeout=90):
    stdin = subprocess.DEVNULL if data is None else None
    return subprocess.run(args, stdin=stdin, input=data, env=env, cwd=ROOT,
                          capture_output=True, check=True, timeout=timeout).stdout


def build_hub():
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("PG", "AW_"))}
    build = command(["cargo", "build", "--locked", "-p", "aw-hub", "--message-format=json"],
                    env=env, timeout=1200)
    outputs = [json.loads(line) for line in build.splitlines()]
    [binary] = [r["executable"] for r in outputs if r["reason"] == "compiler-artifact"
                and r.get("executable") and r["target"]["name"] == "aw-hub"]
    return binary


@contextmanager
def postgres():
    """TASK-10-style isolation with all utility output captured, not inherited."""
    with tempfile.TemporaryDirectory(prefix="aw-t11-pg-") as tmp:
        root = Path(tmp)
        data = root / "data"
        pwfile = root / "password"
        password = secrets.token_hex(32)
        pwfile.write_text(password + "\n", encoding="ascii")
        command(["initdb", "-D", data, "-U", USER, "--pwfile", pwfile,
                 "--auth=scram-sha-256", "--locale=C", "--encoding=UTF8"], env=ENV)
        pwfile.unlink()
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        ctl = ["pg_ctl", "-D", data, "-w", "-t", "30"]
        options = f"-h 127.0.0.1 -p {port} -c unix_socket_directories='' -c timezone=UTC"
        try:
            command([*ctl, "-l", root / "server.log", "-o", options, "start"], env=ENV)
            command(["createdb", "-w", "-h", "127.0.0.1", "-p", str(port), "-U", USER,
                     DATABASE], env=dict(ENV, PGPASSWORD=password, PGSSLMODE="disable"))
            yield f"postgres://{USER}:{password}@127.0.0.1:{port}/{DATABASE}?sslmode=disable"
        finally:
            if (data / "postmaster.pid").is_file():
                command([*ctl, "-m", "fast", "stop"], env=ENV)


class Database:
    """Only called with a fresh SCRAM loopback URL from postgres()."""
    def __init__(self, fixture):
        url = urlsplit(fixture)
        require(url.scheme == "postgres" and url.hostname == "127.0.0.1" and url.port
                and url.username == USER and url.password and url.path == "/" + DATABASE
                and url.query == "sslmode=disable" and not url.fragment, "fixture database")
        self.env = dict(ENV, PGHOST="127.0.0.1", PGPORT=str(url.port), PGDATABASE=DATABASE,
                        PGUSER=USER, PGPASSWORD=url.password, PGSSLMODE="disable",
                        PGCONNECT_TIMEOUT="5")
        self.roles = {role: secrets.token_hex(32) for role in ("migration", "runtime", "backup")}
        # Only fixed role names and random hex; never put the passwords on argv.
        self.sql("".join(f"CREATE ROLE t11_{r} LOGIN PASSWORD '{pw}';"
                         for r, pw in self.roles.items()) +
                 f"GRANT CREATE ON DATABASE {DATABASE} TO t11_migration;"
                 "GRANT CREATE ON SCHEMA public TO t11_migration;")

    def sql(self, statement):
        return command(["psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1"],
                       data=statement.encode(), env=self.env).decode().strip()

    def dsn(self, role):
        return (f"postgres://t11_{role}:{self.roles[role]}@127.0.0.1:"
                f"{self.env['PGPORT']}/{DATABASE}?sslmode=disable")

    def as_role(self, role):
        return dict(self.env, PGUSER="t11_" + role, PGPASSWORD=self.roles[role])

    def migrate(self, binary):
        command([binary, "migrate"], env=dict(ENV, AW_HUB_MIGRATION_DATABASE_URL=self.dsn("migration")))
        self.sql("""
            GRANT USAGE ON SCHEMA aw TO t11_runtime, t11_backup;
            GRANT SELECT ON public._sqlx_migrations TO t11_runtime, t11_backup;
            GRANT SELECT ON ALL TABLES IN SCHEMA aw TO t11_backup;
            GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA aw TO t11_runtime;
        """)

    def fingerprint(self):
        # The source is stopped; compare actual ordered rows, not just counts.
        tables = ["public._sqlx_migrations", "aw.memberships", "aw.tasks", "aw.workspace_clocks",
                  "aw.operations", "aw.outbox_events", "aw.audit_records", "aw.artifact_versions",
                  "aw.artifact_blob_refs", "aw.artifact_blobs"]
        result = {}
        for table in tables:
            rows = self.sql(f"SELECT row_to_json(t)::text FROM {table} t ORDER BY 1;")
            require(rows, "empty fixture relation")
            result[table] = sha256(rows.encode()).digest()
        return result


@contextmanager
def hub(binary, db, root):
    setup = secrets.token_hex(32)
    digest = sha256(b"aw/bootstrap/v1\0" + setup.encode()).hexdigest()
    env = dict(ENV, AW_HUB_LISTEN_ADDR="127.0.0.1:0", AW_HUB_DATABASE_URL=db.dsn("runtime"),
               AW_HUB_ARTIFACT_ROOT=str(root), AW_HUB_TRUSTED_ORIGIN=ORIGIN,
               AW_HUB_BOOTSTRAP_SECRET_DIGEST=digest, AW_HUB_CSRF_HMAC_KEY=secrets.token_hex(32),
               AW_HUB_DEPLOYMENT_INCARNATION=str(uuid4()))
    with subprocess.Popen([binary, "serve"], env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        try:
            require(select.select([proc.stdout], [], [], 15)[0], "Hub startup")
            message = proc.stdout.readline(100)
            match = re.fullmatch(rb"aw-hub: listening on port ([0-9]+)\n", message)
            require(match, "Hub listener")
            port = int(match[1])
            probe = Client(port)
            require(probe.get("/health/live") == {"status": "up"}, "liveness")
            require(probe.get("/health/ready") == {"status": "ready"}, "readiness")
            yield port, setup
            require(proc.poll() is None, "Hub exited early")
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise


class Client:
    def __init__(self, port):
        self.port = port
        self.incarnation = None
        self.headers = {"X-AW-Version": "1.0", "Origin": ORIGIN}

    def request(self, method, path, expected, body=None):
        headers = self.headers.copy()
        if body is not None:
            headers["Idempotency-Key"] = str(uuid4())
            if isinstance(body, bytes):
                headers["Content-Type"] = "application/octet-stream"
            else:
                headers["Content-Type"] = "application/json"
                body = json.dumps(body)
        conn = HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.request(method, path, body, headers)
            response = conn.getresponse()
            data = response.read(65537)
            require(response.status == expected and len(data) <= 65536, "HTTP result")
            require(response.getheader("X-Request-ID") and
                    "no-store" in response.getheader("Cache-Control", ""), "response headers")
            if expected == 204:
                return
            if response.headers.get_content_type() == "application/octet-stream":
                require(expected == 200 and response.getheader("X-Content-Type-Options") == "nosniff",
                        "download headers")
                return data
            require(response.headers.get_content_type() == "application/json", "JSON result")
            obj = json.loads(data)
            if response.getheader("Set-Cookie"):
                self.headers["Cookie"] = response.getheader("Set-Cookie").split(";", 1)[0]
                identity = obj.get("identity", obj)
                self.headers["X-AW-CSRF"] = identity["csrf_token"]
                self.incarnation = UUID(identity["deployment_incarnation"])
            return obj
        finally:
            conn.close()

    def get(self, path, status=200):
        return self.request("GET", path, status)

    def create(self, path, body):
        return self.request("POST", path, 201, body)


def seed(port, setup, passwords):
    owner, member = Client(port), Client(port)
    account = owner.create("/v1/auth/bootstrap", {
        "setup_secret": setup, "email": OWNER, "password": passwords[OWNER],
        "display_name": "Coordinator", "workspace_name": "Drill"})
    workspace = str(UUID(account["workspace"]["workspace_id"]))
    prefix = "/v1/workspaces/" + workspace
    invite = owner.create(prefix + "/invitations", {"email": MEMBER, "role": "member"})
    member.request("POST", "/v1/auth/invitations/accept", 200, {
        "invite_secret": invite["invite_secret"], "email": MEMBER, "password": passwords[MEMBER],
        "display_name": "Observer"})
    project = owner.create(prefix + "/projects", {"name": "Private rehearsal", "review_policy": {}})
    tasks = prefix + "/tasks"
    task = owner.create(tasks, {"project_id": project["project_id"], "title": "Rehearsal task",
                                "description": "Read after restart", "priority": 0,
                                "acceptance_criteria": ["Preserve revision"]})
    uploads = prefix + "/artifact-uploads"
    upload = owner.create(uploads, {"project_id": project["project_id"], "name": "sample.bin",
                                    "media_type": "text/plain", "size_bytes": str(len(BLOB)),
                                    "sha256": DIGEST})
    uri = uploads + "/" + upload["upload_id"]
    require(owner.request("PUT", uri + "/content", 200, BLOB)["status"] == "staged", "stage")
    artifact = owner.create(uri + "/publish", {})
    require(artifact["sha256"] == DIGEST, "artifact digest")
    content = (prefix + "/artifacts/" + artifact["artifact_id"] + "/versions/"
               + artifact["artifact_version_id"] + "/content")
    return owner, member, workspace, tasks, task, content


def readback(owner, member, tasks, task, content, measure=False):
    path = tasks + "/" + task["task_id"]

    def detail():
        require(owner.get(path) == task, "task readback")

    def listing():
        # Projection intentionally redacts the author and optional assignment.
        projected = dict(task, author=None, assigned_principal_id=None)
        require(owner.get(tasks) == {"items": [projected], "next_cursor": None}, "task listing")

    member.get(path, 404)
    require(member.get(tasks) == {"items": [], "next_cursor": None}, "restricted list")
    member.get(content, 404)
    require(owner.get(content) == BLOB, "artifact readback")
    if measure:
        return profile(detail, listing)
    detail()
    listing()


def read_blob(root, workspace):
    """Fixed synthetic key, private root, no staging paths or arbitrary archive input."""
    key = Path("blobs") / str(UUID(workspace)) / "sha256" / DIGEST[:2] / DIGEST
    path = root
    require(not root.is_symlink() and root.is_dir(), "invalid artifact directory")
    for part in key.parts:
        path /= part
        require(not path.is_symlink(), "linked blob path")
    require(path.is_file() and path.stat().st_size == len(BLOB), "blob size")
    data = path.read_bytes()
    require(sha256(data).hexdigest() == DIGEST, "blob digest")
    return key, data


def rehearsal(tmp, binary):
    source, destination = tmp / "source", tmp / "destination"
    source.mkdir()
    destination.mkdir()
    passwords = {name: secrets.token_hex(24) for name in (OWNER, MEMBER)}
    with postgres() as fixture:
        db = Database(fixture)
        db.migrate(binary)
        with hub(binary, db, source) as (port, setup):
            owner, member, workspace, tasks, task, content = seed(port, setup, passwords)
            sample = readback(owner, member, tasks, task, content, measure=True)
            # Only a quiescent fixture with no outstanding ownership or effects is supported.
            for user in (owner, member):
                user.request("POST", "/v1/auth/logout", 204)
                user.get("/v1/auth/session", 401)
        start = perf_counter_ns()
        require(db.sql("""SELECT NOT EXISTS (SELECT FROM aw.web_sessions WHERE revoked_at IS NULL)
                         AND NOT EXISTS (SELECT FROM aw.api_tokens)
                         AND NOT EXISTS (SELECT FROM aw.task_leases)
                         AND NOT EXISTS (SELECT FROM aw.external_operations)
                         AND NOT EXISTS (SELECT FROM aw.jobs);""") == "t", "unexpected active work")
        fingerprint = db.fingerprint()
        require(db.sql("""SELECT workspace_id, encode(sha256, 'hex'), byte_count
                          FROM aw.artifact_blob_refs JOIN aw.artifact_blobs
                          USING (workspace_id, sha256) WHERE state = 'available';""")
                == f"{workspace}|{DIGEST}|{len(BLOB)}", "CAS reference")
        key, blob = read_blob(source, workspace)
        archive = command(["pg_dump", "-w", "-Fc", "--no-acl", "--no-owner"],
                          env=db.as_role("backup"))
        require(archive.startswith(b"PGDMP"), "database capture")
        checksum = sha256(archive).digest()
        capture_ms = elapsed_ms(start)

    # No original server is left running. No external files, destinations or DSNs accepted.
    start = perf_counter_ns()
    with postgres() as fixture:
        db = Database(fixture)
        require(sha256(archive).digest() == checksum, "database archive checksum")
        command(["pg_restore", "-w", "--no-acl", "--no-owner", "--single-transaction",
                 "--exit-on-error", "--dbname", DATABASE], data=archive, env=db.as_role("migration"))
        db.migrate(binary)
        require(db.fingerprint() == fingerprint, "restored rows")
        (destination / key.parent).mkdir(parents=True)
        with (destination / key).open("xb") as stream:
            stream.write(blob)
        read_blob(destination, workspace)
        with hub(binary, db, destination) as (port, _):
            for user, email in ((owner, OWNER), (member, MEMBER)):
                user.port = port
                user.get("/v1/auth/session", 401)
                original = user.incarnation
                user.request("POST", "/v1/auth/login", 200,
                             {"email": email, "password": passwords[email]})
                require(original and user.incarnation != original, "fresh incarnation")
            require(owner.incarnation == member.incarnation, "same destination")
            readback(owner, member, tasks, task, content)
            restore_ms = elapsed_ms(start)
    return {"mode": "development-only", "load": sample, "dump_bytes": len(archive),
            "artifact_bytes": len(blob), "capture_ms": capture_ms, "restore_to_readback_ms": restore_ms,
            "checked_tables": len(fingerprint), "E2E-20": "NOT_RUN", "production": "BLOCKED",
            "RPO": "UNVERIFIED", "RTO": "UNVERIFIED"}


def main():
    args = sys.argv[1:]
    if args in (["-h"], ["--help"]):
        print(__doc__, USAGE, sep="\n")
        return 0
    if args:
        print(USAGE, file=sys.stderr)
        return 2
    if sys.platform != "linux" or os.geteuid() == 0:
        raise SystemExit("Use a private, non-root Linux workspace.")
    try:
        for name in ("postgres", "initdb", "pg_ctl", "createdb", "pg_dump", "pg_restore", "psql"):
            require(command([name, "--version"], env=ENV).split()[2] == b"18.7", "toolchain")
        binary = build_hub()
        with tempfile.TemporaryDirectory(prefix="aw-t11-") as scratch:
            result = rehearsal(Path(scratch), binary)
        print(json.dumps(dict(result, python=platform.python_version(), postgres="18.7"), sort_keys=True))
    except Exception as error:
        # Never include service output, URLs, exception text or fixture data in the report.
        print("TASK-11 diagnostic failed:", type(error).__name__, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
