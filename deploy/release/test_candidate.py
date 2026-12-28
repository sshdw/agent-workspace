"""Offline packaging regressions. Dummy bytes are never executed."""

from pathlib import Path
import re
import tempfile
import subprocess
import sys
import unittest
from unittest.mock import patch

import candidate as c
import evidence as e


class Archive(unittest.TestCase):
    def setUp(self):
        self.sha = c.git("rev-parse", "HEAD").decode().strip()
        self.manifest, self.files = c.source_files(self.sha)
        for name in c.BINARIES:
            self.files[f"bin/{name}"] = b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00"
        self.files.update({
            "web/index.html": (b'<script src="/assets/index-ABC.js"></script>'
                               b'<link href="/assets/index-abc.css">'),
            "web/assets/index-ABC.js": b"test", "web/assets/index-abc.css": b"test",
        })

    def test_argument_errors_do_not_echo_values(self):
        proc = subprocess.run([sys.executable, "-B", c.__file__, "private-fixture-value"],
                              capture_output=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertNotIn(b"private-fixture-value", proc.stdout + proc.stderr)

    def test_integrity_and_external_pin(self):
        raw = c.pack(self.manifest, self.files)
        c.verify(raw, c.digest(raw), self.sha)
        with self.assertRaises(ValueError):
            c.verify(raw, "0" * 64, self.sha)
        with self.assertRaises(ValueError):
            c.verify(raw + b"unexpected", c.digest(raw + b"unexpected"), self.sha)

    def test_rewritten_manifest_is_not_the_authority(self):
        for change in ({"tag": "v1.0.0"}, {"commit": "0" * 40}, {"release": "APPROVED"},
                       {"migration_versions": [1, 8]}, {"OQ-007": "CLOSED"}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                raw = c.pack({**self.manifest, **change}, self.files)
                c.verify(raw, c.digest(raw), self.sha)

    def test_unexpected_files_and_sql_drift(self):
        for path in (".env", "web/assets/index-ABC.js.map", "web/unused.js", "../extra",
                     "migrations/0008_git_reviews.sql", "migrations/0009_folders_created_at.sql",
                     "migrations/0010_project_description_repository_links.sql",
                     "migrations/0011_agent_service_authority.sql",
                     "migrations/0012_audit_dlq_recovery.sql",
                     "migrations/0013_unreviewed.sql"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                raw = c.pack(self.manifest, {**self.files, path: b"wrong"})
                c.verify(raw, c.digest(raw), self.sha)

    def test_missing_web_asset_or_dangerous_reference(self):
        del self.files["web/assets/index-abc.css"]
        raw = c.pack(self.manifest, self.files)
        with self.assertRaises(KeyError):
            c.verify(raw, c.digest(raw), self.sha)
        with self.assertRaises(ValueError):
            c.assets(b'src="/assets/../ignore.js" href="/assets/index-a.css"')

    def test_preserve_existing_and_reject_links(self):
        with tempfile.TemporaryDirectory() as name:
            original = Path(name) / "original"
            c.create(original, b"first")
            with self.assertRaises(FileExistsError):
                c.create(original, b"second")
            link = original.with_name("link")
            link.symlink_to(original)
            with self.assertRaises(OSError):
                c.read(link, 10)
            self.assertEqual(original.read_bytes(), b"first")
            with patch.object(c, "ROOT", Path(name)), self.assertRaises(ValueError):
                c.create(Path(name) / "output.tar", b"not in the checkout")


class Evidence(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "index.json"
        self.identity = {"commit": "a" * 40, "archive_sha256": "b" * 64}
        self.template = e.inventory(*self.identity.values())
        self.index = e.inventory(*self.identity.values())

    def report(self):
        self.path.write_bytes(c.encoded(self.index))
        with patch("builtins.print") as diagnostic:
            e.report(self.template, self.path, c.read)
        self.assertIn("Release BLOCKED", diagnostic.call_args.args[0])

    def test_pinned_scope(self):
        self.assertEqual({key for key in e.CASES if key.startswith("E2E-")},
                         {f"E2E-{i:02d}" for i in range(1, 26)})
        checklist = (c.ROOT / "docs/08-operations/RELEASE-CHECKLIST.md").read_text()
        numbers = re.findall(r"^\| (\d+) \|", checklist, re.MULTILINE)
        self.assertEqual([f"CHECK-{int(n):02d}" for n in numbers], e.CHECKS)
        self.assertEqual(len(e.CHECKS), 12)
        self.report()

    def test_missing_or_override(self):
        for key in ("OQ-007", "E2E-25", "CHECK-03", "CHECK-12"):
            row = self.index["rows"][key]
            row["status"] = "NOT_RUN"
            with self.assertRaises(ValueError):
                self.report()
            row["status"] = "BLOCKED"
        del self.index["rows"]["E2E-01"]
        with self.assertRaises(ValueError):
            self.report()

    def test_non_authoritative_gate_always_exits_nonzero(self):
        self.path.write_bytes(c.encoded(self.index))
        archive = self.path.parent / "draft.tar"
        archive.write_bytes(b"test")
        argv = ["candidate.py", "gate", self.identity["commit"], str(archive),
                "--sha256", self.identity["archive_sha256"], "--evidence", str(self.path)]
        with (patch.object(sys, "argv", argv), patch.object(c, "check_head"),
              patch.object(c, "verify"), patch("builtins.print")):
            self.assertEqual(c.main(), 2)

    def test_duplicate_key_or_different_candidate(self):
        with self.assertRaises(ValueError):
            e.report(self.template, self.path, lambda *_: b'{"rows":{},"rows":{}}')
        self.index["archive_sha256"] = "0" * 64
        with self.assertRaises(ValueError):
            self.report()

    def test_external_reports_must_match_candidate_and_assertions(self):
        key = "E2E-01"
        record = {**self.identity, "id": key, "status": "REPORTED_PASS",
                  "command": "test", "environment": "test", "observed": "test",
                  "reviewer": "test", "evidence_kind": "real_product",
                  "assertions": dict.fromkeys(e.CASES[key], True)}
        for change in ({"commit": "d" * 40}, {"id": "E2E-02"}, {"assertions": {}},
                       {"evidence_kind": "fixture"}, {"reviewer": ""}, {}):
            data = c.encoded({**record, **change})
            checksum = c.digest(data)
            path = self.path.parent / f"{checksum}.json"
            path.write_bytes(data)
            self.index["rows"][key] = {"status": "REPORTED_PASS", "record_sha256": checksum}
            if change:
                with self.subTest(change=change), self.assertRaises(ValueError):
                    self.report()
            else:
                self.report()
                path.write_bytes(data + b"\n")
                with self.assertRaises(ValueError):
                    self.report()
