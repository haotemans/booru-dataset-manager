"""Synthetic PE headers test packaging, not the compiled Windows executables."""
import json
from pathlib import Path
import shutil
import stat
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from scripts import bdm_windows_package as package


class ProvenanceTests(unittest.TestCase):
    env = dict(GITHUB_EVENT_NAME="pull_request", GITHUB_SHA="a" * 40,
               BDM_HEAD_SHA="b" * 40, GITHUB_RUN_ID="123", GITHUB_RUN_ATTEMPT="2",
               GITHUB_REPOSITORY="owner/repo")

    def test_merge_sha_and_pr_head_are_distinct(self):
        with patch.object(package.subprocess, "check_output", side_effect=["a" * 40, "b" * 40]):
            build = package.provenance(self.env)
        self.assertEqual(build["commit"], "a" * 40)
        self.assertEqual(build["head"], "b" * 40)

    def test_unexpected_parent_or_checkout_is_rejected(self):
        for actual in [("a" * 40, "c" * 40), ("c" * 40, "b" * 40)]:
            with patch.object(package.subprocess, "check_output", side_effect=actual):
                with self.assertRaisesRegex(ValueError, "Checkout"):
                    package.provenance(self.env)

    def test_push_does_not_require_a_second_parent(self):
        with patch.object(package.subprocess, "check_output", return_value="a" * 40) as git:
            build = package.provenance(dict(self.env, GITHUB_EVENT_NAME="push", BDM_HEAD_SHA="a" * 40))
        self.assertEqual(build["commit"], build["head"])
        git.assert_called_once_with(["git", "rev-parse", "HEAD"], text=True)


class PackageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        source = Path(temp.name)
        (source / "target/release").mkdir(parents=True)
        (source / "scripts").mkdir()
        header = b"MZ" + bytes(58) + (64).to_bytes(4, "little")
        header += b"PE\0\0\x64\x86" + bytes(18) + b"\x0b\x02"
        for name in package.EXES:
            (source / "target/release" / name).write_bytes(header + name.encode())
        for name in package.SCRIPTS:
            (source / name).write_text("# script")
        (source / "WEBP-NOTICE.txt").write_text("Fixture license notice")
        (source / ".env").write_text("not part of the package")
        self.build = {"commit": "a" * 40, "run_id": 123, "attempt": 1}
        self.digest = package.stage(source, source / "stage", self.build)
        self.copy = source / "download"
        shutil.copytree(source / "stage", self.copy)

    def verify(self):
        package.verify(self.copy, self.build, self.digest)

    def test_downloaded_copy_has_only_the_expected_files(self):
        self.verify()
        self.assertFalse((self.copy / ".env").exists())
        self.assertEqual(json.loads((self.copy / "BUILD.json").read_bytes()), self.build)
        self.assertEqual(len((self.copy / "SHA256SUMS").read_text().splitlines()), 18)
        self.assertEqual((self.copy / "WEBP-NOTICE.txt").read_text(), "Fixture license notice")
        for name in ("artist_dataset_preflight.py", "artist_style.py",
                     "artist_style_gallery.py", "artist_timeline.html",
                     "bdm_visual_eval.py", "bdm_visual_trial.py",
                     "bdm_vision_host.py", "bdm_edit_review.py"):
            self.assertTrue((self.copy / "scripts" / name).is_file())
        self.assertTrue((self.copy / "scripts" / "portable_batch.py").is_file())

    def test_wrong_attempt_rejected_even_for_same_commit(self):
        self.build["attempt"] = 2
        with self.assertRaisesRegex(ValueError, "different commit, run or attempt"):
            self.verify()

    def test_tampered_desktop_even_with_replaced_checksums(self):
        with (self.copy / "bdm-desktop.exe").open("ab") as f:
            f.write(b"modified")
        with self.assertRaisesRegex(ValueError, "Payload checksum"):
            self.verify()
        (self.copy / "SHA256SUMS").write_bytes(package.checksums(self.copy).encode())
        with self.assertRaisesRegex(ValueError, "pre-upload"):
            self.verify()

    def test_missing_cli(self):
        (self.copy / "bdm.exe").unlink()
        with self.assertRaisesRegex(ValueError, "Missing"):
            self.verify()

    def test_reject_non_x64_or_truncated_executable(self):
        exe = self.copy / "bdm.exe"
        for bad in (exe.read_bytes().replace(b"\x64\x86", b"\x4c\x01"), b"MZ"):
            exe.write_bytes(bad)
            with self.assertRaisesRegex(ValueError, "x64"):
                self.verify()

    def test_missing_scripts_directory(self):
        (self.copy / "scripts").rename(self.copy.parent / "removed")
        with self.assertRaisesRegex(ValueError, "Missing"):
            self.verify()

    def test_unknown_empty_directory_is_not_an_allowed_payload(self):
        (self.copy / "scripts" / "cache").mkdir()
        with self.assertRaisesRegex(ValueError, "unexpected"):
            self.verify()

    def test_reject_hardlinked_payload_including_manifest_before_reading(self):
        for name in ("bdm.exe", "SHA256SUMS"):
            with self.subTest(name=name):
                path = self.copy / name
                alias = self.copy.parent / "alias"
                alias.hardlink_to(path)
                try:
                    with patch.object(package, "sha256", wraps=package.sha256) as digest:
                        with self.assertRaisesRegex(ValueError, "link"):
                            self.verify()
                        digest.assert_not_called()
                finally:
                    alias.unlink()

    def test_reparse_points_are_rejected_before_opening_the_manifest(self):
        # Exercise the Windows reparse flag even on CI runners without junction support.
        original = Path.lstat
        for path in (self.copy, self.copy / "scripts", self.copy / "SHA256SUMS"):
            def attributes(target):
                info = original(target)
                if target == path:
                    return SimpleNamespace(st_mode=info.st_mode, st_nlink=info.st_nlink,
                                           st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
                return info

            with self.subTest(path=path), patch.object(Path, "lstat", attributes):
                with patch.object(package, "sha256", wraps=package.sha256) as digest:
                    with self.assertRaisesRegex(ValueError, "link"):
                        self.verify()
                    digest.assert_not_called()

    def test_undeclared_extra_file(self):
        (self.copy / "private.sqlite").touch()
        with self.assertRaisesRegex(ValueError, "unexpected"):
            self.verify()

    def test_gallery_receipt_binds_exact_cli_to_isolated_fixture_and_package(self):
        scratch_paths = []

        def observe(binary, scratch):
            self.assertEqual(binary, (self.copy / "bdm.exe").resolve())
            self.assertEqual(scratch.parent, self.copy.resolve().parent)
            self.assertNotEqual(scratch, self.copy.resolve())
            self.assertEqual(list(scratch.iterdir()), [])
            scratch_paths.append(scratch)
            (scratch / "catalog.sqlite3").touch()
            return {"originals": 1, "source_files": 2}

        with patch.object(package, "check_gallery_cli", side_effect=observe) as run:
            receipt = package.verify_gallery_cli(self.copy, self.build, self.digest, "44", "b" * 64)
        run.assert_called_once()
        self.assertFalse(scratch_paths[0].exists())
        self.assertEqual(receipt["status"], "SYNTHETIC_PASS")
        self.assertEqual(receipt["scope"], "windows-packaged-cli-gallery")
        self.assertEqual(receipt["build"], self.build)
        self.assertEqual(receipt["package_id"], 44)
        self.assertEqual(receipt["checksums_sha256"], self.digest)
        self.assertEqual(receipt["artifact_sha256"], "b" * 64)
        self.assertEqual(receipt["bdm_sha256"], package.sha256(self.copy / "bdm.exe"))
        self.assertEqual(receipt["source_files"], 2)

    def test_gallery_does_not_run_unverified_package_or_mint_receipt_after_mutation(self):
        with patch.object(package, "check_gallery_cli") as run:
            with self.assertRaisesRegex(ValueError, "artifact identity"):
                package.verify_gallery_cli(self.copy, self.build, self.digest, "0", "b" * 64)
            with self.assertRaisesRegex(ValueError, "pre-upload digest"):
                package.verify_gallery_cli(self.copy, self.build, "f" * 64, "44", "b" * 64)
        run.assert_not_called()

        def mutate(binary, _scratch):
            with binary.open("ab") as stream:
                stream.write(b"tampered")
            return {}

        with patch.object(package, "check_gallery_cli", side_effect=mutate):
            with self.assertRaisesRegex(ValueError, "Payload checksum"):
                package.verify_gallery_cli(self.copy, self.build, self.digest, "44", "b" * 64)


if __name__ == "__main__":
    unittest.main()
