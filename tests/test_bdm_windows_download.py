"""Exercise the repository's same-ID readback routing and fresh paths locally."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest

REPO = Path(__file__).resolve().parents[1]
ACTION = (REPO / ".github/actions/windows-package-download/action.yml").read_text()
WORKFLOW = (REPO / ".github/workflows/ci.yml").read_text()
SETUP = "Reserve empty download directories"
PUBLISH = "Publish successful download for mandatory verification"


def section(name):
    return ACTION.split(f"    - name: {name}\n", 1)[1].split("\n    - name:", 1)[0]


def run_step(name, temp, **env):
    code = textwrap.dedent(section(name).split("      run: |\n", 1)[1])
    return subprocess.run(
        [sys.executable, "-c", code],
        env={**os.environ, "RUNNER_TEMP": str(temp), **env},
        capture_output=True,
        text=True,
        check=False,
    )


class WindowsReadbackTests(unittest.TestCase):
    def test_retry_uses_same_upload_id_and_verification_remains_required(self):
        self.assertEqual(ACTION.count("uses: actions/download-artifact@37930b1c2abaa49bbe596cd826c3c89aef350131"), 2)
        self.assertEqual(ACTION.count("artifact-ids: ${{ inputs.artifact-id }}"), 2)
        self.assertEqual(ACTION.count("continue-on-error: true"), 1)
        first = section("Download exact artifact")
        retry = section("Retry exact artifact once in a fresh directory")
        self.assertIn("continue-on-error: true", first)
        self.assertNotIn("continue-on-error:", retry)
        self.assertIn("steps.first.outcome == 'failure'", retry)
        self.assertIn("time.sleep(10)", ACTION)
        self.assertIn("artifact-id: ${{ steps.upload.outputs.artifact-id }}", WORKFLOW)
        self.assertIn("run: python scripts/bdm_windows_package.py verify", WORKFLOW)
        self.assertIn("discover -s tests -p 'test_portable_batch.py' -v", WORKFLOW)

    def test_both_python_versions_run_against_the_same_verified_package(self):
        build = WORKFLOW.split("\n  build-windows:\n", 1)[1].split("\n  windows-gui:", 1)[0]
        first = build.index("Verify batch transfer with the downloaded Windows package\n")
        second = build.index("Verify batch transfer with the downloaded Windows package on Python 3.15")
        before = build.index("Verify retrieved payload and run the packaged CLI offline")
        after = build.index("Reverify Windows package after both Python versions")
        self.assertLess(before, first)
        self.assertLess(first, second)
        self.assertLess(second, after)
        self.assertIn("python-version: '3.12'", build[:before])
        self.assertIn("python-version: '3.15'", build[first:second])
        for stage in (build[first:second], build[second:after]):
            self.assertIn("BDM_TEST_BIN: ${{ runner.temp }}/bdm-windows-downloaded/bdm.exe", stage)
            self.assertIn("BDM_TEST_SCRIPTS: ${{ runner.temp }}/bdm-windows-downloaded/scripts", stage)
            self.assertIn("PYTHONDONTWRITEBYTECODE: '1'", stage)
            self.assertIn("discover -s tests -p 'test_portable_batch.py' -v", stage)
            self.assertNotIn("continue-on-error:", stage)
        self.assertIn("BDM_CHECKSUMS_SHA256: ${{ steps.package.outputs.checksums_sha256 }}", build[after:])
        self.assertIn("run: python scripts/bdm_windows_package.py verify", build[after:])

    def test_only_successful_slot_is_published(self):
        for slot in ("first", "retry"):
            with self.subTest(slot=slot), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                setup = run_step(SETUP, root, ARTIFACT_ID="1615")
                self.assertEqual(setup.returncode, 0, setup.stderr)
                for name in ("first", "retry"):
                    folder = root / f"bdm-windows-download-{name}"
                    self.assertEqual(list(folder.iterdir()), [])
                    (folder / f"from-{name}").write_text(name)
                result = run_step(PUBLISH, root, DOWNLOAD_SLOT=slot)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(
                    [p.name for p in (root / "bdm-windows-downloaded").iterdir()],
                    [f"from-{slot}"],
                )

    def test_missing_id_or_reused_directory_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for bad in ("", "0", "1,2", "1x", " 2"):
                self.assertNotEqual(run_step(SETUP, root, ARTIFACT_ID=bad).returncode, 0)
                self.assertEqual(list(root.iterdir()), [])
            (root / "bdm-windows-download-retry").mkdir()
            self.assertNotEqual(run_step(SETUP, root, ARTIFACT_ID="1").returncode, 0)
            self.assertNotEqual(run_step(PUBLISH, root, DOWNLOAD_SLOT="").returncode, 0)
            self.assertFalse((root / "bdm-windows-downloaded").exists())

    def test_does_not_replace_an_existing_package(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(run_step(SETUP, root, ARTIFACT_ID="1").returncode, 0)
            dest = root / "bdm-windows-downloaded"
            dest.mkdir()
            (dest / "existing").write_text("keep")
            self.assertNotEqual(run_step(PUBLISH, root, DOWNLOAD_SLOT="first").returncode, 0)
            self.assertEqual((dest / "existing").read_text(), "keep")
