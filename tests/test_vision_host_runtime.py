"""Trusted host callbacks / real BDM / temporary synthetic gallery. No model."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest

from bench_vision_run import fixture

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import bdm_vision_host as host


@unittest.skipUnless(os.environ.get("BDM_TEST_BIN"), "requires BDM_TEST_BIN")
class HostRuntime(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name).resolve()
        library = root / "library"
        library.mkdir()
        self.config = dict(bdm=Path(os.environ["BDM_TEST_BIN"]).resolve(),
                           catalog=root / "catalog.sqlite3", project_root=root,
                           library_root=library, max_calls=1, model="fixture-host",
                           run_id="test", joint_finish=True)
        self.cli("init", {})
        png = root / "image.png"
        png.write_bytes(fixture(1))
        media = self.cli("import_local", {"paths": [str(png)], "collection": "fixture",
                                            "minimum_short_side": 1, "model": "test",
                                            "reason": "synthetic"})["items"][0]["id"]
        self.config["job_id"] = self.cli("job_submit", dict(
            request_id="host-test", mode="curate", media_ids=[media], outputs=["caption"],
            vision_agent={"preferred_model": "fixture-host"}))["job_id"]
        self.cli("jobs_tick", {})

    def cli(self, operation, payload):
        c = self.config
        result = subprocess.run([c["bdm"], operation, "--catalog", c["catalog"],
                                 "--project-root", c["project_root"], "--library-root",
                                 c["library_root"], "--allow-writes", "--input", "-"],
                                capture_output=True, timeout=30, check=True,
                                input=json.dumps(payload).encode())
        return json.loads(result.stdout)

    def test_amount_and_calls_are_reserved_before_any_preview(self):
        with sqlite3.connect(self.config["catalog"]) as db:
            db.execute("INSERT INTO agent_vision_limits VALUES(?,1,2,100)",
                       (self.config["job_id"],))
        db.close()
        for n, quote, expected in [(0, None, "job_cost_unverifiable"),
                                   (1, 101, "job_cost_limit")]:
            config = dict(self.config, run_id=f"attempt-{n}", max_cost_microusd=quote)
            summary = host.run(**config, approve=lambda scope: True,
                               infer=lambda *_: self.fail("overspend"))
            self.assertEqual(summary["reason"], expected)
            self.assertEqual(summary["dispatched"], 0)

        def infer(policy, frame, image):
            self.assertEqual(frame["max_cost_microusd"], 100)
            return dict(request_id=frame["request_id"], model="fixture-host",
                        model_version="synthetic", cost_microusd=38,
                        inspected_preview_sha256=hashlib.sha256(image).hexdigest(),
                        payload=dict(decision="keep", style="flat", retained_elements=[],
                                     reason="test fixture"),
                        annotation=dict(caption="A solid square with a flat fill.", reason="test"))

        summary = host.run(**self.config, max_cost_microusd=100,
                           approve=lambda scope: scope["max_cost_microusd"] == 100, infer=infer)
        self.assertEqual(summary["completed_items"], 1)
        usage = self.cli("job_status", dict(job_id=self.config["job_id"], include_usage=True))["host_usage"]
        self.assertEqual(usage["dispatches"]["metrics"]["cost_microusd"], 38)

    def test_handoff_during_inference_drains_the_original_joint_response_once(self):
        job = dict(job_id=self.config["job_id"])

        def infer(policy, frame, image):
            result = self.cli("job_control", dict(job, action="handoff_human", finish_inflight=True))
            self.assertEqual(result["handoff_pending"], "human")
            during = self.cli("job_status", job)
            self.assertEqual((during["handoff"], during["handoff_pending"]), ("agent", "human"))
            self.assertFalse(self.cli("work_claim", dict(job, owner="other", limit=1))["items"])
            return dict(request_id=frame["request_id"], model="fixture-host",
                        model_version="synthetic", cost_microusd=38,
                        inspected_preview_sha256=hashlib.sha256(image).hexdigest(),
                        payload=dict(decision="keep", style="flat", retained_elements=[],
                                     reason="test fixture"),
                        annotation=dict(caption="A solid square with a flat fill.", reason="test"))

        summary = host.run(**self.config, approve=lambda _: True, infer=infer)
        self.assertEqual((summary["dispatched"], summary["completed_items"]), (1, 1))
        self.assertEqual(summary["accepted_receipts"], 1)
        after = self.cli("job_status", dict(job, include_usage=True))
        self.assertEqual(after["state"], "completed")
        self.assertNotIn("handoff_pending", after)
        self.assertEqual(after["host_usage"]["dispatches"]["metrics"]["cost_microusd"], 38)

    def test_denial_does_not_claim_then_authorized_joint_step_records_once(self):
        def infer(policy, frame, image):
            self.assertEqual(policy["schema"], "bdm-vision-host-v1")
            self.assertTrue(frame["joint_finish"])
            self.assertEqual(frame["model"], "fixture-host")
            self.assertTrue(image.startswith(b"\xff\xd8"))
            return dict(request_id=frame["request_id"], model="fixture-host",
                        model_version="synthetic", inspected_preview_sha256=hashlib.sha256(image).hexdigest(),
                        payload=dict(decision="keep", style="flat", retained_elements=[],
                                     reason="test fixture"),
                        annotation=dict(caption="A solid square with a flat fill.", reason="test"))

        query = dict(job_id=self.config["job_id"], include_usage=True)
        with self.assertRaises(PermissionError):
            host.run(**self.config, approve=lambda _: False, infer=infer)
        self.assertEqual(self.cli("job_status", query)["items"][0]["generation"], 0)

        def approve(scope):
            self.assertEqual(scope["job_images"], 1)
            self.assertEqual(scope["max_calls"], 1)
            self.assertEqual(scope["model"], "fixture-host")
            self.assertIsNone(scope["cost"])
            return True
        summary = host.run(**self.config, approve=approve, infer=infer)
        self.assertEqual(summary["completed_items"], 1)
        usage = self.cli("job_status", query)["host_usage"]
        self.assertEqual(usage["reports"], 1)
        self.assertEqual(usage["dispatches"]["accepted"], 1)
        self.assertIsNone(usage["dispatches"]["metrics"]["cost_microusd"])

    def test_replaced_catalog_with_same_job_number_requires_new_approval(self):
        def approve(scope):
            self.assertFalse(scope["overwrite"])
            self.assertEqual(scope["library_root"], str(self.config["library_root"]))
            db = self.config["catalog"]
            copy = db.with_name("restored.sqlite3")
            shutil.copyfile(db, copy)
            copy.replace(db)
            return True

        with self.assertRaisesRegex(PermissionError, "scope changed"):
            host.run(**self.config, approve=approve, infer=lambda *_: self.fail("not authorized"))
        state = self.cli("job_status", {"job_id": self.config["job_id"]})
        self.assertEqual(state["items"][0]["generation"], 0)

    def test_sdk_abort_is_not_retried_or_converted_to_a_success(self):
        calls = []

        def infer(policy, frame, image):
            calls.append(frame["request_id"])
            raise TimeoutError()

        with self.assertRaises(TimeoutError):
            host.run(**self.config, approve=lambda _: True, infer=infer)
        usage = self.cli("job_status", dict(job_id=self.config["job_id"], include_usage=True))["host_usage"]
        self.assertEqual(usage["reports"], 0)
        self.assertEqual(usage["dispatches"]["unconfirmed"], 1)
        self.assertEqual([r["request_id"] for r in usage["dispatches"]["pending_sample"]], calls)
