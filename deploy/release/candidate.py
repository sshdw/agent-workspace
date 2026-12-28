"""Build and inspect an unsigned, local TASK-12 draft. No publication path."""

import argparse
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
BINARIES = ("aw", "aw-hub", "aw-runner")
MIGRATIONS = (
    "0001_foundation.sql",
    "0007_usage.sql",
    "0008_git_reviews.sql",
    "0009_folders_created_at.sql",
    "0010_project_description_repository_links.sql",
    "0011_agent_service_authority.sql",
    "0012_audit_dlq_recovery.sql",
)
SQL = "crates/persistence/migrations"
LOCKS = ("Cargo.lock", "apps/web/package-lock.json")
TOOLS = {"rust": "1.97.1", "node": "24.16.0", "npm": "11.13.0"}
TARGET = "x86_64-unknown-linux-gnu"
MAX_ARCHIVE = 128 * 1024 * 1024


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(data):
    return sha256(data).hexdigest()


def encoded(obj):
    return (json.dumps(obj, indent=2, sort_keys=True) + "\n").encode()


def git(*args):
    return subprocess.check_output(["git", "--no-replace-objects", *args], cwd=ROOT,
                                   stderr=subprocess.PIPE)


def check_head(commit):
    require(re.fullmatch("[0-9a-f]{40}", commit) and
            git("rev-parse", "HEAD").decode().strip() == commit, "wrong commit")
    require(not git("status", "--porcelain", "--untracked-files=normal"),
            "use a clean checkout; keep all artifacts outside it")


def source_files(commit):
    """Fetch authoritative bytes, not files from an earlier build or local .env."""
    def blob(name):
        return git("show", f"{commit}:{name}")

    cargo = tomllib.loads(blob("Cargo.toml").decode())["workspace"]["package"]
    web = json.loads(blob("apps/web/package.json"))
    require(cargo["version"] == web["version"] == "0.1.0" and
            cargo["rust-version"] == TOOLS["rust"] and
            web["engines"] == {k: TOOLS[k] for k in ("node", "npm")},
            "package or toolchain pins changed; review the draft profile")
    names = git("ls-tree", "--name-only", f"{commit}:{SQL}").decode().splitlines()
    require(tuple(names) == MIGRATIONS, "migration set changed")
    payload = {name: blob(name) for name in ("LICENSE", "CHANGELOG.md")}
    for name in MIGRATIONS:
        # Match the application's SQLx checksum input even on a CRLF checkout.
        payload[f"migrations/{name}"] = blob(f"{SQL}/{name}").replace(b"\r\n", b"\n")
    manifest = {
        "format": "aw-local-draft-1", "commit": commit, "tag": None,
        "version": cargo["version"], "target": TARGET, "tools": TOOLS,
        "postgresql": "18.7", "migration_versions": [1, 7, 8, 9, 10, 11, 12],
        "locks_sha256": {name: digest(blob(name)) for name in LOCKS},
        "release": "BLOCKED", "OQ-007": "OPEN",
    }
    return manifest, payload


def assets(index):
    refs = re.findall(r'(?:src|href)="([^"]+)"', index.decode())
    expected = r"/assets/index-[A-Za-z0-9_-]+\."
    require(len(refs) == 2 and all(any(re.fullmatch(expected + ext, ref)
                                      for ref in refs) for ext in ("js", "css")),
            "unexpected SPA entry points")
    return [ref[1:] for ref in refs]


def pack(manifest, files):
    """One canonical byte encoding. No file paths, owners or times from the host."""
    checksums = {name: digest(data) for name, data in files.items()}
    payload = {**files, "manifest.json": encoded({**manifest, "files_sha256": checksums})}
    result = io.BytesIO()
    with tarfile.open(fileobj=result, mode="w:", format=tarfile.USTAR_FORMAT) as tar:
        for name, data in sorted(payload.items()):
            require(data, "empty artifact")
            item = tarfile.TarInfo(name)
            item.size = len(data)
            item.mode = 0o755 if name.startswith("bin/") else 0o644
            tar.addfile(item, io.BytesIO(data))
    return result.getvalue()


def verify(raw, expected, commit):
    """Check against a separately saved digest and the pinned Git source; never extract."""
    require(len(raw) <= MAX_ARCHIVE and digest(raw) == expected, "archive digest mismatch")
    manifest, files = source_files(commit)
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as tar:
        def member(name):
            entry = tar.getmember(name)
            require(entry.type == tarfile.REGTYPE and 0 < entry.size <= len(raw)
                    and not entry.issparse(), "invalid archive member")
            return tar.extractfile(entry).read()

        index = member("web/index.html")
        files["web/index.html"] = index
        for ref in assets(index):
            files[f"web/{ref}"] = member(f"web/{ref}")
        for name in BINARIES:
            binary = member(f"bin/{name}")
            require(binary.startswith(b"\x7fELF\x02\x01") and
                    binary[18:20] == b"\x3e\x00", "expected a Linux x86-64 binary")
            files[f"bin/{name}"] = binary
        # Recreate, rather than trusting paths, checksums or metadata in the tar.
        require(raw == pack(manifest, files), "noncanonical or inconsistent draft")


def compile_draft(work, commit):
    """Compile a tracked snapshot in a new directory using trusted, pre-cached tools."""
    src = work / "src"
    src.mkdir()
    archive = git("archive", "--format=tar", commit, "Cargo.toml", "Cargo.lock",
                  "rust-toolchain.toml", "crates", "apps/web", "docs/03-contracts")
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:") as tar:
        require(all(entry.isfile() or entry.isdir() for entry in tar), "unexpected source link")
        tar.extractall(src, filter="data")
    env = {k: os.environ[k] for k in ("PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME")
           if k in os.environ}
    env.update(CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="5", RUSTUP_TOOLCHAIN=TOOLS["rust"],
               npm_config_offline="true", npm_config_ignore_scripts="true",
               npm_config_userconfig=os.devnull, npm_config_update_notifier="false")
    cargo = Path(env.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    remaps = [f"--remap-path-prefix={cargo}=/cargo", f"--remap-path-prefix={src}=/source"]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(remaps)
    web = src / "apps/web"

    def version(*args):
        return subprocess.check_output(args, cwd=src, env=env, text=True).strip()

    require(version("rustc", "-V").split()[1] == TOOLS["rust"] and
            version("cargo", "-V").split()[1] == TOOLS["rust"] and
            f"host: {TARGET}" in version("rustc", "-vV").splitlines() and
            version("node", "-v") == "v" + TOOLS["node"] and
            version("npm", "-v") == TOOLS["npm"], "wrong native toolchain")
    for cwd, cmd in (
        (web, "npm ci --offline --strict-peer-deps --engine-strict --ignore-scripts --no-audit --no-fund"),
        (web, "npm run typecheck"), (web, "npm test"), (web, "npm run build"),
        (src, f"cargo build --offline --release --workspace --locked --target {TARGET}"),
    ):
        subprocess.run(cmd.split(), cwd=cwd, env=env, check=True, stdout=sys.stderr)
    manifest, files = source_files(commit)
    for name in LOCKS:
        require(digest((src / name).read_bytes()) == manifest["locks_sha256"][name],
                "build modified a lockfile")
    for name in MIGRATIONS:
        require((src / SQL / name).read_bytes().replace(b"\r\n", b"\n") ==
                files[f"migrations/{name}"], "build input migration drift")

    def artifact(path):
        require(path.resolve(strict=True) == path and path.is_file(),
                "expected regular in-tree build output")
        return read(path, MAX_ARCHIVE)

    for name, args, code, marker in (
        ("aw", ["mcp"], 6, b"capability_unavailable"),
        ("aw-runner", ["pause"], 2, b"unsupported"),
        ("aw-hub", ["serve"], 1, b"missing or invalid AW_HUB_DATABASE_URL"),
    ):
        path = src / "target" / TARGET / "release" / name
        files[f"bin/{name}"] = artifact(path)
        result = subprocess.run([path, *args], env={}, cwd=src, capture_output=True, timeout=10)
        require(result.returncode == code and marker in result.stdout + result.stderr,
                f"unexpected {name} startup boundary")
    # No recursive dist copy: source maps, stale files and other outputs stay out.
    dist = web / "dist"
    files["web/index.html"] = artifact(dist / "index.html")
    for ref in assets(files["web/index.html"]):
        files[f"web/{ref}"] = artifact(dist / ref)
    return pack(manifest, files)


def create(output, data):
    """Link completed bytes without replacing an old draft on retry or a race."""
    require(not output.resolve().is_relative_to(ROOT), "output must be outside checkout")
    with tempfile.NamedTemporaryFile(dir=output.parent) as temp:
        temp.write(data)
        temp.flush()
        os.fsync(temp.fileno())
        os.link(temp.name, output)


def read(path, limit):
    # Linux draft profile: open once, refusing symlinks and blocking special files.
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        info = os.fstat(stream.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_size <= limit, "invalid file type or size")
        data = stream.read(limit + 1)
    require(len(data) <= limit, "oversized file")
    return data


class Parser(argparse.ArgumentParser):
    def error(self, message):
        # argparse's default diagnostics can echo unexpected private values.
        self.exit(1, "Invalid arguments. See --help. Release BLOCKED.\n")


def main():
    parser = Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument("action", choices=("build", "verify", "inventory", "gate"))
    parser.add_argument("commit", help="full reviewed Git SHA of this checkout")
    parser.add_argument("archive", type=Path)
    parser.add_argument("--sha256", help="trusted digest recorded by build")
    parser.add_argument("--evidence", type=Path, help="private external evidence index")
    args = parser.parse_args()
    check_head(args.commit)
    if args.action == "build":
        require(args.sha256 is None and args.evidence is None, "unexpected build arguments")
        require(not args.archive.resolve().is_relative_to(ROOT) and not args.archive.exists(),
                "choose a new archive outside the checkout")
        with tempfile.TemporaryDirectory() as directory:
            data = compile_draft(Path(directory).resolve(), args.commit)
        checksum = digest(data)
        verify(data, checksum, args.commit)
        check_head(args.commit)
        create(args.archive, data)
        print(checksum)
        return 0

    require(args.sha256 and not args.archive.resolve().is_relative_to(ROOT),
            "expected trusted digest and external archive")
    verify(read(args.archive, MAX_ARCHIVE), args.sha256, args.commit)
    if args.action == "verify":
        require(args.evidence is None, "unexpected evidence argument")
        print("Draft integrity checked. Production release BLOCKED.")
        return 0
    if not args.evidence or args.evidence.resolve().is_relative_to(ROOT):
        parser.error("expected external evidence path")
    from evidence import inventory, report

    template = inventory(args.commit, args.sha256)
    if args.action == "inventory":
        create(args.evidence, encoded(template))
        print("Empty evidence inventory created. No scenarios executed.")
        return 0
    report(template, args.evidence, read)
    return 2


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError, AttributeError, RecursionError,
            subprocess.SubprocessError, tarfile.TarError) as exc:
        # Never echo operator-provided evidence, file paths or command diagnostics here.
        sys.exit(f"Invalid draft or failed check ({type(exc).__name__}). Release BLOCKED.")
