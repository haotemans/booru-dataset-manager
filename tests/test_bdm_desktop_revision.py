"""Exercise the real desktop Cargo build script without building the GUI or accessing the network."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


DESKTOP = Path(__file__).resolve().parents[1] / "apps" / "desktop"


class DesktopBuildRevisionTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name, "repo")
        self.root = Path(tmp.name)
        self.env = {
            **os.environ,
            "CARGO_TARGET_DIR": str(self.root / "target"),
            "GIT_DEFAULT_REF_FORMAT": "files",
            "LC_ALL": "C",
        }
        self.env.pop("GITHUB_SHA", None)
        for key in ["GIT_WORK_TREE", "GIT_DIR", "GIT_INDEX_FILE", "GIT_COMMON_DIR"]:
            self.env.pop(key, None)
        self.init_repo(self.repo)

    def init_repo(self, repo, *args):
        desktop = repo / "apps/desktop"
        (desktop / "src").mkdir(parents=True)
        (desktop / "brand").mkdir()
        # Git does not check out empty directories; a missing watched
        # directory would force Cargo to rebuild and mask stale metadata.
        shutil.copyfile(DESKTOP / "brand/README.md", desktop / "brand/README.md")
        for name in ["build.rs", "brand_icon.rs"]:
            shutil.copyfile(DESKTOP / name, desktop / name)
        (desktop / "Cargo.toml").write_text(
            '[package]\nname="revision-probe"\nversion="0.1.0"\nedition="2021"\n')
        (desktop / "src/main.rs").write_text(
            'fn main(){print!("{}", env!("BDM_GIT_REVISION"));}')
        self.git("init", "-b", "main", *args, cwd=repo)
        self.git("add", "apps", cwd=repo)
        self.git("commit", "-m", "initial", cwd=repo)

    def git(self, *args, cwd=None):
        return subprocess.check_output(
            ["git", "-c", "user.name=BDM Test", "-c", "user.email=test@localhost",
             "-c", "commit.gpgsign=false", *args], env=self.env,
            cwd=cwd or self.repo, text=True, stderr=subprocess.PIPE).strip()

    def revision(self, cwd=None, **extra_env):
        return subprocess.check_output(
            ["cargo", "run", "--offline", "--quiet"], cwd=(cwd or self.repo) / "apps/desktop",
            env={**self.env, **extra_env}, text=True).strip()

    def test_non_main_commit_and_packed_branch(self):
        self.git("switch", "-c", "feature/brand")
        # Both main and feature are initially loose, as in a normal working clone.
        self.assertEqual(self.revision(), self.git("rev-parse", "HEAD"))
        self.git("commit", "--allow-empty", "-m", "feature-only move")
        self.assertEqual(self.revision(), self.git("rev-parse", "HEAD"))
        self.git("pack-refs", "--all")
        self.assertEqual(self.revision(), self.git("rev-parse", "HEAD"))
        self.git("commit", "--allow-empty", "-m", "new loose ref after packing")
        self.assertEqual(self.revision(), self.git("rev-parse", "HEAD"))

    def test_linked_and_detached_worktree(self):
        wt = self.root / "linked"
        self.git("worktree", "add", "-b", "other", str(wt))
        self.assertEqual(self.revision(wt), self.git("rev-parse", "HEAD", cwd=wt))
        self.git("commit", "--allow-empty", "-m", "worktree commit", cwd=wt)
        self.assertEqual(self.revision(wt), self.git("rev-parse", "HEAD", cwd=wt))
        self.git("switch", "--detach", "HEAD~1", cwd=wt)
        self.assertEqual(self.revision(wt), self.git("rev-parse", "HEAD", cwd=wt))

    def test_linked_reftable_observes_shared_branch_updates(self):
        probe = self.root / "probe"
        probe.mkdir()
        try:
            self.git("init", "--ref-format=reftable", cwd=probe)
        except subprocess.CalledProcessError as error:
            if "unknown option" in error.stderr and "ref-format" in error.stderr:
                self.skipTest("installed Git does not support reftable")
            raise
        repo = self.root / "reftable"
        self.init_repo(repo, "--ref-format=reftable")
        self.assertEqual(self.git("rev-parse", "--show-ref-format", cwd=repo), "reftable")
        wt = self.root / "linked"
        self.git("worktree", "add", "-b", "other", str(wt), cwd=repo)
        original = self.git("rev-parse", "HEAD", cwd=wt)
        self.assertEqual(self.revision(wt), original)
        self.git("commit", "--allow-empty", "-m", "branch moved elsewhere", cwd=repo)
        expected = self.git("rev-parse", "HEAD", cwd=repo)
        self.assertNotEqual(expected, original)
        self.git("update-ref", "refs/heads/other", expected, original, cwd=repo)
        self.assertEqual(self.git("rev-parse", "HEAD", cwd=wt), expected)
        self.assertEqual(self.revision(wt), expected)

    def test_archive_and_ci_override(self):
        # An exported BDM source tree nested in a different Git repo must not
        # claim the enclosing repository's commit as its build revision.
        archive = self.repo / "exported-source"
        shutil.copytree(self.repo / "apps", archive / "apps")
        self.assertEqual(self.revision(archive), "unknown")
        self.assertEqual(self.revision(archive, GITHUB_SHA="a" * 40), "a" * 40)


if __name__ == "__main__":
    unittest.main()
