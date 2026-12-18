"""Run one disposable TASK-10 diagnostic. No remote target or product acceptance mode."""
import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
USER = "aw_foundation_admin"
DATABASE = "aw_foundation_test"


@contextmanager
def postgres():
    """Use only a new, private, loopback cluster, never a supplied administrator URL."""
    env = {k: v for k, v in os.environ.items()
           if k in {"PATH", "SystemRoot", "LD_LIBRARY_PATH", "TMP", "TEMP", "TMPDIR"}}
    version = subprocess.check_output(["postgres", "--version"], env=env, text=True)
    if version.split()[2] != "18.7":
        raise SystemExit("Put the project-pinned PostgreSQL 18.7 binaries on PATH first.")
    with tempfile.TemporaryDirectory(prefix="aw-t10-") as tmp:
        data = Path(tmp) / "data"
        pwfile = Path(tmp) / "pg-password"
        password = secrets.token_hex(32)
        pwfile.write_text(password + "\n", encoding="ascii")
        subprocess.run(["initdb", "-D", data, "-U", USER, "--pwfile", pwfile,
                        "--auth=scram-sha-256", "--locale=C", "--encoding=UTF8"],
                       check=True, stdout=subprocess.DEVNULL, env=env)
        pwfile.unlink()
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        ctl = ["pg_ctl", "-D", data, "-w", "-t", "30"]
        options = f"-h 127.0.0.1 -p {port} -c unix_socket_directories='' -c timezone=UTC"
        try:
            subprocess.run([*ctl, "-l", Path(tmp) / "server.log", "-o", options, "start"],
                           env=env, check=True)
            subprocess.run(["createdb", "-w", "-h", "127.0.0.1", "-p", str(port), "-U", USER,
                            DATABASE], env=dict(env, PGPASSWORD=password), check=True)
            yield f"postgres://{USER}:{password}@127.0.0.1:{port}/{DATABASE}?sslmode=disable"
        finally:
            if (data / "postmaster.pid").exists():
                subprocess.run([*ctl, "-m", "fast", "stop"], env=env, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--spa", action="store_true",
                        help="Build the installed Human UI and inspect the same Hub in Chromium")
    parser.add_argument("--chromium", type=Path, help="Optional test browser executable for --spa")
    args = parser.parse_args()
    if args.chromium and not args.spa:
        parser.error("--chromium needs --spa")
    env = {k: v for k, v in os.environ.items()
           if not k.upper().startswith(("AW_", "PG", "VITE_"))}
    if args.spa:
        subprocess.run(["npm", "run", "build"], cwd=ROOT / "apps/web", env=env, check=True)
        env["AW_TASK10_SPA"] = "1"
        if args.chromium:
            env["AW_TASK10_CHROMIUM"] = str(args.chromium.resolve(strict=True))
    subprocess.run(["cargo", "build", "--locked", "-p", "aw"], cwd=ROOT, env=env, check=True)
    subprocess.run(["cargo", "test", "--locked", "--test", "cli_mcp_parity"],
                   cwd=ROOT, env=env, check=True)
    with postgres() as db:
        subprocess.run(["cargo", "test", "--locked", "--test", "integration_smoke",
                        "--", "--include-ignored", "--nocapture"], cwd=ROOT, check=True,
                       env=dict(env, AW_FOUNDATION_ADMIN_DATABASE_URL=db))


if __name__ == "__main__":
    main()
