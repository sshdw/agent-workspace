"""Synthetic format-1 protocol checks; these are not product acceptance tests."""

import copy
import json
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

import acceptance_driver as driver

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run_acceptance as runner


CASE = {"id": "SYNTHETIC", "task": "test", "profile": "product", "assertions": ["observed"]}
MANIFEST = {CASE["id"]: CASE}
REQUEST = {"format": 1, "run_id": "run-1", "case": CASE}


class RequestTests(unittest.TestCase):
    def test_rejects_invalid_envelope_and_identity(self):
        invalid = [None, [], {}, {**REQUEST, "extra": 1},
                   {**REQUEST, "format": True}, {**REQUEST, "format": 2},
                   {**REQUEST, "run_id": "  "}, {**REQUEST, "run_id": 1},
                   {**REQUEST, "case": None}, {**REQUEST, "case": {"id": 1}}]
        for payload in invalid:
            with self.subTest(payload=payload), self.assertRaises(driver.DriverError):
                driver.read_request(payload, MANIFEST)

    def test_rejects_unknown_or_changed_manifest_case(self):
        for case in ({**CASE, "id": "unknown"}, {**CASE, "task": "changed"},
                     {**CASE, "assertions": ["different"]}, {**CASE, "extra": 1}):
            with self.subTest(case=case), self.assertRaises(driver.DriverError):
                driver.read_request({**REQUEST, "case": case}, MANIFEST)

    def test_duplicate_json_members_rejected_at_any_depth(self):
        for payload in ('{"format": 1, "format": 1}', '{"case": {"id": "a", "id": "b"}}'):
            with self.subTest(payload=payload), self.assertRaises(driver.DriverError):
                json.loads(payload, object_pairs_hook=driver.unique_object)

    def test_observation_requires_exact_names_and_boolean_values(self):
        request = driver.read_request(REQUEST, MANIFEST)
        observations = [None, driver.Observation("", {"observed": True}),
                        driver.Observation("ref", {}),
                        driver.Observation("ref", {"observed": True, "extra": True}),
                        driver.Observation("ref", {"observed": 1}),
                        driver.Observation("ref", {"observed": "true"})]
        for observation in observations:
            with self.subTest(observation=observation), self.assertRaises(driver.DriverError):
                driver.evidence_response(request, observation)

    def test_unregistered_case_fails_closed_over_stdio(self):
        inventory = json.loads(driver.MANIFEST.read_text(encoding="utf-8"))
        payload = {"format": 1, "run_id": "synthetic-run", "case": inventory["cases"][0]}
        completed = subprocess.run([sys.executable, "-B", str(Path(driver.__file__))],
                                   input=json.dumps(payload), capture_output=True,
                                   text=True, encoding="utf-8", timeout=10, check=False)
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(completed.stdout, "")
        self.assertIn("case has no registered acceptance handler", completed.stderr)


class RunnerRejectionTests(unittest.TestCase):
    def run_with_result(self, mutate, case=CASE):
        def respond(*args, **kwargs):
            request = json.loads(kwargs["input"])
            result = {"case_id": case["id"], "run_id": request["run_id"],
                      "evidence_kind": "real_provider_integration" if case["profile"] == "provider" else "real_product",
                      "evidence_ref": "synthetic-reference", "assertions": {"observed": True}}
            mutate(result)
            return subprocess.CompletedProcess(args[0], 0, json.dumps(result), "")
        with mock.patch.object(runner.subprocess, "run", side_effect=respond):
            return runner.execute_case("synthetic-driver", case, 1)

    def test_rejects_identity_and_evidence_mismatches(self):
        cases = [("case_id", "other", "identity mismatch"),
                 ("run_id", "other", "identity mismatch"),
                 ("evidence_kind", "mock", "required runtime evidence kind"),
                 ("evidence_ref", "  ", "omitted the evidence reference"),
                 ("assertions", {}, "assertions differ"),
                 ("assertions", {"observed": True, "extra": True}, "assertions differ")]
        for field, value, reason in cases:
            with self.subTest(field=field, value=value):
                status, detail = self.run_with_result(lambda result: result.update({field: value}))
                self.assertEqual(status, "FAILED")
                self.assertIn(reason, detail)

    def test_rejects_non_true_assertions_including_integer_one(self):
        for value in (False, 1, "true", None):
            with self.subTest(value=value):
                status, detail = self.run_with_result(lambda result: result.update(assertions={"observed": value}))
                self.assertEqual((status, detail), ("FAILED", "at least one assertion failed"))

    def test_provider_requires_provider_evidence_kind(self):
        case = {**CASE, "profile": "provider"}
        status, detail = self.run_with_result(lambda result: result.update(evidence_kind="real_product"), case)
        self.assertEqual(status, "FAILED")
        self.assertIn("required runtime evidence kind", detail)

    def test_transport_and_decode_failures(self):
        outcomes = [(subprocess.TimeoutExpired("driver", 1), "driver deadline exceeded"),
                    (OSError(), "driver launch failed"),
                    (UnicodeError(), "driver emitted invalid UTF-8"),
                    (subprocess.CompletedProcess([], 2, "", ""), "driver exit 2"),
                    (subprocess.CompletedProcess([], 0, "not json", ""), "invalid driver evidence"),
                    (subprocess.CompletedProcess([], 0, "[]", ""), "driver evidence must be an object")]
        for outcome, reason in outcomes:
            with self.subTest(reason=reason):
                kwargs = {"side_effect": outcome} if isinstance(outcome, Exception) else {"return_value": outcome}
                with mock.patch.object(runner.subprocess, "run", **kwargs):
                    self.assertEqual(runner.execute_case("synthetic-driver", copy.deepcopy(CASE), 1),
                                     ("FAILED", reason))


if __name__ == "__main__":
    unittest.main()
