"""Exercise the same SHA/ref guard as the hosted soak without running a load test."""
import os
from pathlib import Path
import subprocess
import unittest


ROOT = Path(__file__).resolve().parents[1]


class SoakScope(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()

    def scope(self, ref, *, event="workflow_dispatch", repo="haotemans/booru-dataset-manager", sha=None):
        return subprocess.run(
            ["bash", ".github/scripts/soak-suite.sh"], cwd=ROOT, capture_output=True, text=True,
            env={**os.environ, "GITHUB_EVENT_NAME": event, "GITHUB_REPOSITORY": repo,
                 "GITHUB_SHA": sha or self.sha, "GITHUB_REF": ref},
        )

    def test_all_exact_manual_candidates_keep_their_own_artifact_names(self):
        for version in ("v5", "v6", "v6.1"):
            suite = f"bdm-{version}-soak"
            with self.subTest(suite=suite):
                run = self.scope(f"refs/heads/validation/{suite}/{self.sha}")
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertEqual(run.stdout.strip(), suite)

    def test_unrelated_mistyped_stale_and_cross_event_candidates_emit_no_evidence_prefix(self):
        prefix = "refs/heads/validation/bdm-v6.1-soak/"
        for ref, changes in [
            ("refs/heads/integration/bdm-v6", {}),
            ("refs/heads/integration/bdm-v6.1", {}),
            (prefix.replace("v6.1", "v61") + self.sha, {}), (prefix + self.sha[:7], {}),
            (prefix + self.sha + "/other", {}), (prefix.replace("heads", "tags") + self.sha, {}),
            (prefix + "a" * 40, {"sha": "a" * 40}),
            (prefix + self.sha, {"event": "pull_request"}), (prefix + self.sha, {"event": "push"}),
            (prefix + self.sha, {"repo": "other/booru-dataset-manager"}),
        ]:
            with self.subTest(ref=ref, changes=changes):
                run = self.scope(ref, **changes)
                self.assertNotEqual(run.returncode, 0)
                self.assertEqual(run.stdout, "")
