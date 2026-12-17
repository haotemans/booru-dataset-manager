"""Synthetic GitHub metadata only. No token, network or artifact download."""
import copy
from pathlib import Path
import unittest

from scripts import bdm_pr_evidence as audit


class Evidence(unittest.TestCase):
    def setUp(self):
        self.sha = "a" * 40
        branch = "feature/bdm-60-pr-evidence"
        self.args = dict(number=7, sha=self.sha, run_id=91)
        self.pr = dict(number=7, html_url=f"https://github.com/{audit.REPO}/pull/7",
                       head=dict(sha=self.sha, ref=branch, repo=dict(full_name=audit.REPO)))
        self.run = dict(id=91, workflow_id=audit.WORKFLOW_ID, status="completed",
                        conclusion="success", head_sha=self.sha, head_branch=branch,
                        jobs_url=f"https://api.github.com/repos/{audit.REPO}/actions/runs/91/jobs",
                        event="pull_request", run_attempt=3,
                        pull_requests=[dict(number=7, head=dict(sha=self.sha))])
        self.win = dict(name="build-windows", run_id=91, status="completed", conclusion="success",
                        run_attempt=3, steps=[dict(name=x, status="completed", conclusion="success")
                                              for x in audit.WINDOWS_STEPS])
        self.gui = dict(name="windows-gui", run_id=91, status="completed", conclusion="success",
                        run_attempt=3, steps=[dict(name=x, status="completed", conclusion="success")
                                              for x in audit.GUI_STEPS])
        self.jobs = dict(jobs=[self.win, self.gui,
                               *[dict(name=x, run_id=91, status="completed", conclusion="success")
                                 for x in audit.REQUIRED - {"build-windows", "windows-gui"}]])
        self.artifact = dict(name="bdm-desktop-windows", id=3, expired=False,
                             size_in_bytes=100, digest="sha256:" + "b" * 64,
                             workflow_run=dict(id=91, repository_id=audit.REPO_ID,
                                               head_repository_id=audit.REPO_ID,
                                               head_sha=self.sha, head_branch=branch))
        self.screens = dict(self.artifact, name="bdm-windows-gui-smoke", id=4)
        self.artifacts = dict(artifacts=[self.artifact, self.screens])

    def check(self):
        return audit.inspect(self.pr, self.run, self.jobs, self.artifacts, **self.args)

    def test_exact_rest_evidence_is_not_merge_approval(self):
        report = self.check()
        self.assertEqual((report["artifact"], report["scope"]), (3, "ci_metadata_only"))
        self.assertTrue(report["event_and_attempt_checked"])

    def test_build_success_without_gui_job_is_not_evidence(self):
        self.jobs["jobs"].remove(self.gui)
        with self.assertRaises(audit.Blocked):
            self.check()

    def test_gui_requires_matching_run_steps_and_artifact(self):
        self.assertEqual(self.check()["gui_artifact"], 4)
        self.gui["run_attempt"] = 2
        with self.assertRaises(audit.Blocked):
            self.check()
        self.gui["run_attempt"] = 3
        for step in self.gui["steps"]:
            step["conclusion"] = "skipped"
            with self.assertRaises(audit.Blocked):
                self.check()
            step["conclusion"] = "success"
        self.screens["expired"] = True
        with self.assertRaises(audit.Blocked):
            self.check()
        self.artifacts["artifacts"].remove(self.screens)
        with self.assertRaises(audit.Blocked):
            self.check()

    def test_capture_is_mandatory_and_uses_build_outputs(self):
        wf = (Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml").read_text()
        gui = wf.split("\n  windows-gui:", 1)[1]
        self.assertIn("needs: build-windows", gui)
        self.assertNotIn("continue-on-error:", gui)
        self.assertIn("artifact-id: ${{ needs.build-windows.outputs.artifact_id }}", gui)
        self.assertIn("BDM_CHECKSUMS_SHA256: ${{ needs.build-windows.outputs.checksums_sha256 }}", gui)
        self.assertLess(gui.index("bdm_windows_package.py verify"), gui.index("id: windows_gui"))
        for name in audit.GUI_STEPS:
            self.assertIn(f"- name: {name}\n", gui)

    def test_foreign_or_stale_run_rejected(self):
        for key, change in [("event", "push"), ("id", 98), ("workflow_id", 1),
                            ("head_branch", "main"), ("head_sha", "e" * 40),
                            ("run_attempt", 4), ("pull_requests", []), ("conclusion", "failure")]:
            with self.subTest(key=key), self.assertRaises(audit.Blocked):
                audit.inspect(self.pr, {**self.run, key: change}, self.jobs, self.artifacts, **self.args)

    def test_dispatch_only_soak_skip_is_neither_failure_nor_acceptance(self):
        job = dict(name="v5-mixed-soak-7200", run_id=91, status="completed", conclusion="skipped")
        self.jobs["jobs"].append(job)
        self.assertEqual(self.check()["scope"], "ci_metadata_only")
        for changes in [dict(name="unexpected-job"), dict(run_id=92), dict(status="in_progress"),
                        dict(conclusion="failure"), dict(conclusion="cancelled"), dict(conclusion="success")]:
            with self.subTest(changes=changes), self.assertRaises(audit.Blocked):
                jobs = {"jobs": [*self.jobs["jobs"][:-1], {**job, **changes}]}
                audit.inspect(self.pr, self.run, jobs, self.artifacts, **self.args)

    def test_partial_repeated_or_failed_job_rejected(self):
        for jobs in [dict(jobs=self.jobs["jobs"][:-1]), {**self.jobs, "total_count": 7},
                     dict(jobs=[self.win, *self.jobs["jobs"]])]:
            with self.assertRaises(audit.Blocked):
                audit.inspect(self.pr, self.run, jobs, self.artifacts, **self.args)
        self.win["conclusion"] = "cancelled"
        with self.assertRaises(audit.Blocked):
            self.check()

    def test_missing_or_skipped_readback_rejected(self):
        self.win["steps"][-1]["conclusion"] = "skipped"
        with self.assertRaises(audit.Blocked):
            self.check()
        self.win["steps"].pop()
        with self.assertRaises(audit.Blocked):
            self.check()

    def test_same_filename_different_attempt_or_head(self):
        self.win["run_attempt"] = 2
        with self.assertRaises(audit.Blocked):
            self.check()
        self.win["run_attempt"] = 3
        self.artifact["workflow_run"]["head_sha"] = "d" * 40
        with self.assertRaises(audit.Blocked):
            self.check()

    def test_expired_duplicate_or_corrupt_digest_rejected(self):
        for key, value in [("expired", True), ("digest", "sha256:broken"), ("size_in_bytes", 0)]:
            with self.subTest(key=key), self.assertRaises(audit.Blocked):
                audit.inspect(self.pr, self.run, self.jobs,
                              dict(artifacts=[{**self.artifact, key: value}]), **self.args)
        self.artifacts["artifacts"].append(copy.deepcopy(self.artifact))
        with self.assertRaises(audit.Blocked):
            self.check()

    def test_projection_reports_its_limit_but_rejects_mixed_evidence(self):
        self.pr = dict(number=7, url=self.pr["html_url"], head=self.pr["head"]["ref"],
                       head_sha=self.sha, head_repo_full_name=audit.REPO)
        with self.assertRaises(audit.Blocked):
            self.check()
        for key in ["event", "run_attempt", "head_sha", "head_branch", "pull_requests"]:
            del self.run[key]
        self.assertFalse(self.check()["event_and_attempt_checked"])
        self.pr["head_repo_full_name"] = "other/repo"
        with self.assertRaises(audit.Blocked):
            self.check()


if __name__ == "__main__":
    unittest.main()
