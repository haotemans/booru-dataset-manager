"""Opt-in trusted BDM binary checks. No actual image judgments or external services."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

from scripts.bdm_core_smoke import png
from scripts.bdm_mixed_soak import CliFailure, publish_recipe
from scripts.bdm_verify_mixed_soak import verify

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"


class FailureEvidence(unittest.TestCase):
    def test_diagnostic_uses_only_allowlisted_public_ids(self):
        secret = "donotpublish_secret"
        rejected = subprocess.CompletedProcess(
            [], 2, json.dumps(dict(status="error", code=secret, error_kind=secret,
                                   message="not for publication")), secret)
        error = CliFailure("gallery_recipe", rejected)
        self.assertEqual(error.fields, dict(operation="gallery_recipe", returncode=2))
        self.assertNotIn(secret, str(error))
        self.assertNotIn("not for publication", str(error))
        for code in ("tool_failed", "recipe_final_revision_changed"):
            recognized = subprocess.CompletedProcess(
                [], 2, json.dumps(dict(status="error", code=code, error_kind="conflict")), "")
            self.assertEqual(CliFailure("gallery_recipe", recognized).fields["code"], code)

    def test_failed_publication_observes_commit_without_second_attempt(self):
        with tempfile.TemporaryDirectory() as temp:
            db = Path(temp).resolve() / "fixture.sqlite"
            with closing(sqlite3.connect(db)) as writer:
                writer.executescript("CREATE TABLE agent_daemon(id INTEGER, heartbeat INTEGER);"
                                     "INSERT INTO agent_daemon VALUES(1,100);")
                calls = []
                failure = CliFailure("gallery_recipe", subprocess.CompletedProcess([], 2, "", ""))

                def reject_once(operation, request, *, write):
                    calls.append((operation, request, write))
                    # A second connection commits while publish_recipe is in
                    # flight. No sleeps, background process or production DB.
                    writer.execute("UPDATE agent_daemon SET heartbeat=103")
                    writer.commit()
                    raise failure

                context = {}
                with self.assertRaises(CliFailure) as raised:
                    publish_recipe(reject_once, {"action": "export"}, db, context)
                self.assertIs(raised.exception, failure)
                self.assertEqual(calls, [("gallery_recipe", {"action": "export"}, True)])
                self.assertEqual(context, {"export_observation": {
                    "catalog_changed_during_call": True,
                    "daemon_heartbeat_changed_during_call": True,
                }})

    def test_unavailable_observer_does_not_create_catalog_or_mask_failure(self):
        with tempfile.TemporaryDirectory() as temp:
            db = Path(temp).resolve() / "missing.sqlite"
            context = {}

            def reject(*args, **kwargs):
                raise RuntimeError("original failure")

            with self.assertRaisesRegex(RuntimeError, "original failure"):
                publish_recipe(reject, {}, db, context)
            self.assertEqual(context, {})
            self.assertFalse(db.exists())


@unittest.skipUnless(os.getenv("BDM_TEST_BIN"), "set BDM_TEST_BIN to a trusted BDM agent")
class Runtime(unittest.TestCase):
    def setUp(self):
        self.bdm = Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True)
        tmp = tempfile.TemporaryDirectory(prefix="bdm-eval-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()

    @unittest.skipUnless(sys.platform == "linux", "daemon process sampler requires /proc")
    def test_daemon_emits_summary_only_after_replay_and_integrity_checks(self):
        result = subprocess.run([sys.executable, SCRIPTS / "bdm_daemon_soak.py", "--bdm", self.bdm,
                                 "--bucket", "--seconds", "1", "--interval", "1"],
                                cwd=self.root, capture_output=True, timeout=35)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertLessEqual(len(rows[0]["cores"]), 4)
        self.assertLessEqual(rows[0]["process_as_limit_bytes"], 8 << 30)
        self.assertEqual(rows[-1]["kind"], "summary")
        self.assertEqual(rows[-1]["completed_jobs"], 1)
        self.assertEqual(rows[-1]["bucket_effects"], 1)
        self.assertGreaterEqual(rows[-1]["rss_hwm_kib"], max(
            row["rss_kib"] for row in rows if row["kind"] == "sample"))

    @unittest.skipUnless(sys.platform == "linux", "daemon process sampler requires /proc")
    def test_mixed_soak_uses_public_cli_and_verifies_effects(self):
        result = subprocess.run([sys.executable, SCRIPTS / "bdm_mixed_soak.py", "--bdm", self.bdm,
                                 "--seconds", "1", "--interval", "1", "--export-every", "1"],
                                cwd=self.root, capture_output=True, timeout=35)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertFalse(rows[0]["network"])
        self.assertEqual(rows[-1]["kind"], "summary")
        self.assertGreaterEqual(rows[-1]["seconds"], 1)
        self.assertGreaterEqual(rows[-1]["crops"], 1)
        self.assertEqual(rows[-1]["crops"], rows[-1]["verified_jobs"])
        self.assertGreaterEqual(rows[-1]["event_pages"], rows[-1]["crops"])
        self.assertEqual(rows[-1]["generated_images"], rows[-1]["crops"] + 1)
        self.assertEqual(rows[-1]["exports"], rows[-1]["crops"])
        self.assertEqual(rows[-1]["exported_images"], rows[-1]["crops"])
        digest = rows[0]["binary_sha256"]
        receipt = result.stdout.splitlines()
        self.assertEqual(verify(receipt, 1, digest, 1, require_integrity=True)["verified_jobs"], rows[-1]["crops"])
        for position, key, invalid in (
            (0, "binary_sha256", "0" * 64), (0, "export_every", 0), (0, "planned_seconds", 7200),
            (2, "elapsed_seconds", 0), (2, "daemon_pid", -1), (2, "exports", 0),
            (-1, "outstanding_leases", 1), (-1, "quick_check", "broken"),
            (-1, "integrity_check", "broken"), (-1, "foreign_key_errors", 1), (-1, "daemon_exit", 1),
            (-1, "verified_jobs", 0), (-1, "exported_images", 0),
        ):
            with self.subTest(key=key):
                tampered = receipt.copy()
                tampered[position] = json.dumps({**rows[position], key: invalid})
                with self.assertRaises(ValueError):
                    verify(tampered, 1, digest, 1)
        legacy = receipt[:-1] + [json.dumps({k: v for k, v in rows[-1].items() if k != "integrity_check"})]
        with self.assertRaisesRegex(ValueError, "full SQLite integrity check"):
            verify(legacy, 1, digest, 1, require_integrity=True)
        for broken in (receipt[:-1], receipt + receipt):
            with self.assertRaises(ValueError):
                verify(broken, 1, digest, 1)

    @unittest.skipUnless(sys.platform == "linux", "daemon process sampler requires /proc")
    def test_failed_export_emits_terminal_diagnostics_before_fixture_cleanup(self):
        # Insert a conflicting file only in the synthetic export destination
        # after inspection. The real CLI must refuse publication.
        wrapper = self.root / "bdm-conflicting-destination"
        wrapper.write_text(
            f"#!{sys.executable}\n"
            "import json, os, pathlib, sys, subprocess\n"
            f"binary = {str(self.bdm)!r}\n"
            "args = sys.argv[1:]\n"
            "if args[0] != 'gallery_recipe':\n"
            "    os.execv(binary, [binary, *args])\n"
            "data = sys.stdin.buffer.read()\n"
            "request = json.loads(data)\n"
            "if request['action'] == 'export':\n"
            "    (pathlib.Path(request['output']) / 'conflict').touch()\n"
            "raise SystemExit(subprocess.run([binary, *args], input=data).returncode)\n",
            encoding="utf-8",
        )
        wrapper.chmod(0o700)
        result = subprocess.run([sys.executable, SCRIPTS / "bdm_mixed_soak.py", "--bdm", wrapper,
                                 "--seconds", "1", "--interval", "1", "--export-every", "1"],
                                cwd=self.root, capture_output=True, timeout=35)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        rows = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertNotIn("summary", [row["kind"] for row in rows])
        end = rows[-1]
        self.assertEqual(end["kind"], "failure")
        self.assertEqual(end["stage"], "export_publish")
        self.assertEqual(end["operation"], "gallery_recipe")
        self.assertEqual((end["code"], end["error_kind"]), ("tool_failed", "storage"))
        self.assertTrue(end["next_import_joined"])
        self.assertEqual(end["cycle"], 1)
        self.assertEqual(end["completed_exports"], 0)
        self.assertFalse(end["export_state"]["plan"])
        self.assertFalse(end["export_state"]["manifest"])
        self.assertTrue(end["daemon_forced_stop"])
        self.assertLess(end["daemon_exit"], 0)
        self.assertIn("available_bytes", end["space_before_export"])
        self.assertIn("available_inodes", end["space_after"])
        self.assertNotIn(str(self.root).encode(), result.stdout)
        self.assertEqual(result.stderr, b"")
        with self.assertRaises(ValueError):
            verify(result.stdout.splitlines(), 1, rows[0]["binary_sha256"], 1)

    @unittest.skipUnless(sys.platform == "linux", "daemon process sampler requires /proc")
    def test_mixed_soak_rejects_damaged_sidecar_in_published_export(self):
        wrapper = self.root / "bdm-damaged-sidecar"
        wrapper.write_text(
            f"#!{sys.executable}\n"
            "import json, os, pathlib, sys, subprocess\n"
            f"binary = {str(self.bdm)!r}\n"
            "args = sys.argv[1:]\n"
            "if args[0] != 'gallery_recipe':\n"
            "    os.execv(binary, [binary, *args])\n"
            "data = sys.stdin.buffer.read()\n"
            "request = json.loads(data)\n"
            "status = subprocess.run([binary, *args], input=data).returncode\n"
            "if status == 0 and request['action'] == 'export':\n"
            "    path = next(pathlib.Path(request['output']).glob('part-*/images/media_*.txt'))\n"
            "    path.write_text('changed after the final receipt', encoding='utf-8')\n"
            "raise SystemExit(status)\n",
            encoding="utf-8",
        )
        wrapper.chmod(0o700)
        result = subprocess.run([sys.executable, SCRIPTS / "bdm_mixed_soak.py", "--bdm", wrapper,
                                 "--seconds", "1", "--interval", "1", "--export-every", "1"],
                                cwd=self.root, capture_output=True, timeout=35)
        self.assertNotEqual(result.returncode, 0)
        rows = [json.loads(line) for line in result.stdout.splitlines()]
        end = rows[-1]
        self.assertEqual((end["kind"], end["stage"], end["failure_type"]),
                         ("failure", "export_verify", "RuntimeError"))
        self.assertTrue(end["export_state"]["manifest"])
        self.assertEqual(end["completed_exports"], 0)
        self.assertNotIn("summary", [row["kind"] for row in rows])
        self.assertNotIn(str(self.root).encode(), result.stdout)
        self.assertEqual(result.stderr, b"")

    def test_assessment_and_reopened_queue_score_the_same_effective_decision(self):
        images = self.root / "samples"
        library = self.root / "library"
        images.mkdir()
        library.mkdir()
        fixture = images / "fixture.png"
        fixture.write_bytes(png())
        gold = self.root / "gold.jsonl"
        template = self.root / "template.jsonl"

        def evaluate(action, labels, *flags, answers=""):
            result = subprocess.run([sys.executable, SCRIPTS / "bdm_visual_eval.py", action,
                                     "--images", images, "--gold", labels, *flags],
                                    input=answers.encode(), cwd=self.root, capture_output=True, timeout=20)
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)

        def call(operation, data=None, *flags):
            args = [self.bdm, operation, "--catalog", self.root / "catalog.sqlite3",
                    "--project-root", self.root, "--library-root", library, "--input", "-", *flags]
            if operation != "list":
                args.append("--allow-writes")
            env = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "SYSTEMROOT"}}
            env.update({k: str(self.root) for k in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")})
            result = subprocess.run(args, cwd=self.root, input=json.dumps(data or {}).encode(),
                                    env=env, capture_output=True, timeout=30)
            self.assertEqual(result.returncode, 0, f"{operation} failed")
            return json.loads(result.stdout)

        evaluate("prepare", template, "--kind", "synthetic")
        labels = dict(decision="defer", watermark=False, groups=["expression_sheet"],
                      eligible_for=["contact_sheet"])
        evaluate("label", template, "--save-as", gold, answers=json.dumps(labels) + "\n")
        call("init")
        imported = call("import_local", dict(paths=[str(fixture)], collection="eval",
                                             reason="synthetic fixture", model="offline"))
        media, = imported["items"]
        job = call("job_submit", dict(mode="curate", outputs=["caption"], media_ids=[media["id"]],
                                      request_id="synthetic-job"))
        call("jobs_tick")
        preview = self.root / "preview.jpg"
        claim = call("work_next", dict(job_id=job["job_id"], owner="synthetic-fixture",
                                       request_id="synthetic-next"), "--output", preview)
        self.assertGreater(preview.stat().st_size, 0)
        # Test data only. No model or person has assessed these pixels.
        payload = dict(model="synthetic", reason="Synthetic restricted-use routing fixture",
                       style="comic", decision="keep", retained_elements=[],
                       curation=dict(artwork_type="expression_sheet", suitable_for=["contact_sheet"],
                                     watermarks=[], strengths=["synthetic example"], defects=[],
                                     confidence=0.95, scores={"completion": 80}))
        assessment = call("work_assess", dict(claim["work"], request_id="test-assessment", payload=payload))
        self.assertEqual(assessment["decision"], "defer")
        self.assertEqual(assessment["image_sha256"], media["sha256"])
        queue = call("list", dict(curation_queue="special_use"))
        for observed in [assessment, queue]:
            file = self.root / "observed.jsonl"
            file.write_text(json.dumps(observed) + "\n", encoding="utf-8")
            report = evaluate("score", gold, "--observations", file)
            self.assertEqual(report["confusion"], {"defer:defer": 1})
            self.assertEqual(report["rates"]["special_use_recall"]["rate"], 1)
            self.assertEqual(report["review_by_image_sha256"], {})
            self.assertFalse(report["host_execution_verified"])
        self.assertEqual(fixture.read_bytes(), png())
