"""Synthetic, offline branch/PR evidence; no writes to the tested repository."""

from contextlib import redirect_stdout, redirect_stderr
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from scripts import bdm_branch_guard as guard


HEAD = "feature/bdm-59-branch-registry"
BASE = "integration/qa"


class Policy(unittest.TestCase):
    def test_all_roles_and_teams(self):
        teams = (["core"] * 4 + ["backend"] * 8 + ["providers"] * 5 + ["ai"] * 5
                 + ["resources"] * 4 + ["frontend"] * 14 + ["agents"] * 8
                 + ["cloud"] * 2 + ["qa"] * 14)
        for n, team in enumerate(teams, 1):
            base = "integration/" + team
            self.assertEqual(guard.target(f"feature/bdm-{n:02}-task"), base)
            self.assertEqual(guard.target(f"fix/bdm-{n:02}-task"), base)
            self.assertEqual(guard.target(base), guard.TOTAL)
        self.assertEqual(guard.target("feature/bdm-00-cloud-development-policy"), BASE)

    def test_ref_tricks_and_protected_branches(self):
        for name in ["main", "codex/bdm-human-agent-handoff", "integration/fake",
                     "feature/bdm-00-other", "feature/bdm-65-a", "feature/bdm-01-a:main",
                     "feature/bdm-1-a", "feature/bdm-59-../main", "fix/bdm-59-x\n"]:
            with self.subTest(name=name), self.assertRaises(ValueError):
                guard.target(name)

    def test_inventory_does_not_infer_open_pr_count(self):
        refs = guard.parse_refs(f"{guard.BASELINE}\trefs/heads/main\n"
                                f"{guard.BASELINE}\trefs/pull/30/head\n")
        info = guard.inventory(refs)
        self.assertEqual((info["branches"], info["pr_head_refs"]), (1, 1))
        self.assertIsNone(info["integrations"][BASE])

    def test_corrupt_or_missing_refs(self):
        line = f"{guard.BASELINE}\trefs/heads/main\n"
        for value in ["", line * 2, line.replace(guard.BASELINE, "0" * 40),
                      line.replace(guard.BASELINE, "abc123"), line.replace("heads", "tags")]:
            with self.assertRaises(ValueError):
                guard.parse_refs(value)


class RealHistory(unittest.TestCase):
    def setUp(self):
        old = Path.cwd()
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        os.chdir(directory.name)
        self.addCleanup(os.chdir, old)
        # Never inherit a checkout's work tree/index, signing identity or hooks.
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        self.start_patch(patch.dict(os.environ, env, clear=True))
        self.git("init", "-q", "-b", HEAD)
        self.base = self.commit("baseline")
        self.sha = self.commit("task")
        self.start_patch(patch.object(guard, "BASELINE", self.base))
        self.refs = {"refs/heads/main": self.base, "refs/heads/" + BASE: self.base,
                     "refs/heads/" + HEAD: self.sha, "refs/pull/99/head": self.sha}
        repo = {"full_name": guard.REPOSITORY}
        self.pr = {"number": 99, "state": "open", "merged": False, "draft": True,
                   "head": {"ref": HEAD, "sha": self.sha, "repo": repo.copy()},
                   "base": {"ref": BASE, "sha": self.base, "repo": repo.copy()}}

    def start_patch(self, patcher):
        patcher.start()
        self.addCleanup(patcher.stop)

    def git(self, *args):
        return subprocess.check_output(["git", *args], text=True).strip()

    def commit(self, name):
        Path("content").write_text(name)
        self.git("add", "content")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                 "commit", "-qm", name)
        return self.git("rev-parse", "HEAD")

    def test_cli_draft_pr_and_preflight_do_not_mutate_refs(self):
        before = self.git("show-ref")
        Path("snapshot").write_text("".join(f"{s}\t{r}\n" for r, s in self.refs.items()))
        Path("pr.json").write_text(json.dumps({"number": 99, "pull_request": self.pr}))
        for args in (["pr", "--event", "pr.json"],
                     ["preflight", "--head", HEAD, "--base", BASE]):
            with patch("sys.argv", ["guard", "--refs", "snapshot", *args, "--sha", self.sha]), \
                    redirect_stdout(StringIO()) as result:
                self.assertEqual(guard.main(), 0)
                report = json.loads(result.getvalue())
                self.assertEqual((report["ahead"], report["behind"]), (1, 0))
        self.assertEqual(self.git("show-ref"), before)

    def test_main_or_wrong_team_preflight_rejected(self):
        for head, base in [(HEAD, "main"), (HEAD, "integration/core"), (guard.TOTAL, "main"),
                           ("main", BASE), (BASE, guard.TOTAL), ("fix/bdm-59-x", BASE)]:
            with self.assertRaises(ValueError):
                guard.preflight(self.refs, head, base, self.sha)

    def test_non_fast_forward_and_missing_objects_rejected(self):
        self.git("checkout", "-q", "--detach", self.base)
        competing = self.commit("other")
        self.git("checkout", "-q", HEAD)
        for sha in [competing, "1" * 40]:
            self.refs["refs/heads/" + HEAD] = sha
            with self.assertRaises(ValueError):
                guard.preflight(self.refs, HEAD, BASE, self.sha)

    def test_ledger_and_policy_do_not_admit_code(self):
        for branch in (guard.LEDGER, guard.POLICY):
            with self.assertRaises(ValueError):
                guard.check_history(branch, self.base, self.sha)
        self.git("checkout", "-q", "--detach", self.base)
        file = Path("docs/v2/PROGRESS.md")
        file.parent.mkdir(parents=True)
        file.write_text("engineering ledger")
        self.git("add", file.as_posix())
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                 "commit", "-qm", "docs only")
        sha = self.git("rev-parse", "HEAD")
        self.assertEqual(guard.target(guard.LEDGER), guard.TOTAL)
        self.assertEqual(guard.check_history(guard.LEDGER, self.base, sha)["ahead"], 1)
        with self.assertRaises(ValueError):
            guard.check_history(guard.POLICY, self.base, sha)

    def test_unrelated_baseline_is_rejected(self):
        with patch.object(guard, "BASELINE", self.sha), self.assertRaises(ValueError):
            guard.preflight(self.refs, HEAD, BASE, self.sha)

    def test_stale_pr_snapshot_or_commit_rejected(self):
        for ref in ["refs/pull/99/head", "refs/heads/" + BASE, "refs/heads/" + HEAD]:
            with self.assertRaises(ValueError):
                guard.check_pr({**self.refs, ref: "1" * 40}, self.pr, self.sha)
        with self.assertRaises(ValueError):
            guard.check_pr(self.refs, self.pr, self.base)

    def test_fork_closed_and_merged_pr_rejected(self):
        for key, value in [("state", "closed"), ("merged", True)]:
            with self.assertRaises(ValueError):
                guard.check_pr(self.refs, {**self.pr, key: value}, self.sha)
        self.pr["head"]["repo"]["full_name"] = "another/project"
        with self.assertRaises(ValueError):
            guard.check_pr(self.refs, self.pr, self.sha)

    def test_main_only_for_explicit_final_review(self):
        self.pr["base"]["ref"] = "main"
        with self.assertRaises(ValueError):
            guard.check_pr(self.refs, self.pr, self.sha, final_review=True)
        self.refs["refs/heads/" + guard.TOTAL] = self.sha
        self.pr["head"]["ref"] = guard.TOTAL
        with self.assertRaises(ValueError):
            guard.check_pr(self.refs, self.pr, self.sha)
        self.assertEqual(guard.check_pr(self.refs, self.pr, self.sha, True)["base"], "main")

    def test_missing_snapshot_is_redacted(self):
        with patch("sys.argv", ["guard", "--refs", "do-not-print", "inventory"]), \
                redirect_stderr(StringIO()) as output:
            self.assertEqual(guard.main(), 1)
            self.assertNotIn("do-not-print", output.getvalue())
