"""Local invariants of the TASK-11 rehearsal, not product security acceptance."""
from contextlib import redirect_stderr, redirect_stdout
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from textwrap import dedent
import unittest
from unittest.mock import patch
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[2]
spec = spec_from_file_location("staging", ROOT / "deploy/staging/run.py")
staging = module_from_spec(spec)
spec.loader.exec_module(staging)
from aw_profile import profile, summarize


class SafetyChecks(unittest.TestCase):
    def test_no_target_or_acceptance_cli(self):
        canary = "sensitive-argument-canary"
        for args in [("--dsn", canary), ("--target=" + canary,), ("--require-acceptance",),
                     ("--production",), ("--help", canary), (canary,)]:
            out, err = io.StringIO(), io.StringIO()
            with patch.object(sys, "argv", ["run.py", *args]), redirect_stdout(out), redirect_stderr(err):
                self.assertEqual(staging.main(), 2)
            self.assertEqual(out.getvalue(), "")
            self.assertEqual(err.getvalue().strip(), staging.USAGE)

    def test_only_exact_help(self):
        for help_flag in ("-h", "--help"):
            out, err = io.StringIO(), io.StringIO()
            with patch.object(sys, "argv", ["run.py", help_flag]), redirect_stdout(out), redirect_stderr(err):
                self.assertEqual(staging.main(), 0)
            self.assertIn(staging.USAGE, out.getvalue())
            self.assertEqual(err.getvalue(), "")

    @unittest.skipUnless(sys.platform == "linux", "Linux-only rehearsal")
    def test_json_output_excludes_child_stdout_and_stderr(self):
        # Actual subprocess I/O; no DB or service is needed to check the framing.
        probe = dedent("""
            import importlib.util
            import sys
            from unittest.mock import patch

            spec = importlib.util.spec_from_file_location("staging", sys.argv.pop())
            staging = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(staging)
            command = staging.command

            def with_fake_versions(args, **kwargs):
                if "--version" in args:
                    return b"PostgreSQL fixture 18.7"
                return command(args, **kwargs)

            def fake_rehearsal(tmp, binary):
                out = staging.command(
                    [sys.executable, "-c",
                     'import sys; print("child stdout canary"); print("child stderr canary", file=sys.stderr)'],
                    env=staging.ENV,
                )
                if out.strip() != b"child stdout canary":
                    raise AssertionError("child capture")
                return {"mode": "development-only"}

            with (
                patch.object(staging.os, "geteuid", return_value=1),
                patch.object(staging, "build_hub", return_value=None),
                patch.object(staging, "rehearsal", fake_rehearsal),
                patch.object(staging, "command", with_fake_versions),
            ):
                sys.exit(staging.main())
        """)
        result = subprocess.run([sys.executable, "-B", "-c", probe, str(ROOT / "deploy/staging/run.py")],
                                capture_output=True, check=True, timeout=10)
        self.assertEqual(result.stderr, b"")
        self.assertEqual(len(result.stdout.splitlines()), 1)
        self.assertEqual(json.loads(result.stdout)["mode"], "development-only")

    def test_database_scope_before_any_subprocess(self):
        base = "postgres://aw_foundation_admin:synthetic@127.0.0.1:1234/aw_foundation_test?sslmode=disable"
        with patch.object(staging, "command") as invoke:
            for url in (base.replace("127.0.0.1", "other.test"), base.replace(":1234", ""),
                        base.replace("aw_foundation_test", "other"), base + "&host=other.test",
                        base.replace("aw_foundation_admin", "other"), base + "#ignored"):
                with self.assertRaises(RuntimeError):
                    staging.Database(url)
            invoke.assert_not_called()

    @unittest.skipUnless(sys.platform == "linux", "Linux-only artifact storage")
    def test_required_blob_missing_corrupt_or_linked(self):
        workspace = str(uuid4())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            key = Path("blobs") / workspace / "sha256" / staging.DIGEST[:2] / staging.DIGEST
            obj = root / key
            obj.parent.mkdir(parents=True)
            for invalid in (None, b"", b"x" * len(staging.BLOB)):
                if invalid is not None:
                    obj.write_bytes(invalid)
                with self.assertRaises(RuntimeError):
                    staging.read_blob(root, workspace)
            obj.write_bytes(staging.BLOB)
            self.assertEqual(staging.read_blob(root, workspace), (key, staging.BLOB))
            obj.rename(root / "original")
            obj.symlink_to(root / "original")
            with self.assertRaises(RuntimeError):
                staging.read_blob(root, workspace)

    @unittest.skipUnless(sys.platform == "linux", "Linux-only rehearsal")
    def test_failure_never_discloses_service_detail(self):
        out = io.StringIO()
        with patch.object(sys, "argv", ["run.py"]), patch.object(staging.os, "geteuid", return_value=1), \
                patch.object(staging, "command", side_effect=RuntimeError("sensitive detail")), \
                redirect_stdout(out), redirect_stderr(out):
            self.assertEqual(staging.main(), 1)
        self.assertEqual(out.getvalue().strip(), "TASK-11 diagnostic failed: RuntimeError")

    def test_nearest_rank(self):
        result = summarize(range(20, 0, -1))
        self.assertEqual(result, {"count": 20, "errors": 0, "p50_ms": 10,
                                  "p95_ms": 19, "max_ms": 20})
        with self.assertRaises(ValueError):
            summarize([])

    def test_failed_warm_read_aborts_profile(self):
        def fail_after_first():
            if fail_after_first.called:
                raise RuntimeError("read failed")
            fail_after_first.called = True

        fail_after_first.called = False
        with self.assertRaisesRegex(RuntimeError, "read failed"):
            profile(fail_after_first, lambda: None)


if __name__ == "__main__":
    unittest.main()
