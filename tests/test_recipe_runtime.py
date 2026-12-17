"""Crash/restart only a throwaway CLI subprocess with generated, reviewed fixtures."""
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import unittest

from bench_vision_run import fixture


def fixture_path(root, path, *, file=False):
    """Accept only existing, unaliased fixture descendants before testing writes."""
    if not path.is_absolute() or root not in path.parents or ".." in path.parts:
        raise ValueError(f"path is not a child of {root}: {path}")
    actual = path.resolve(strict=True)
    if actual != path:
        raise ValueError(f"symbolic link in fixture path: {path}")
    if file:
        info = actual.stat()
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError(f"fixture file must be a regular, unshared file: {path}")
    elif not actual.is_dir():
        raise ValueError(f"fixture directory expected: {path}")
    return actual


def fixture_child(root, name, *, file=False):
    # Reported image/receipt names are components, never absolute or nested paths.
    if Path(name).parts != (name,) or name in (".", ".."):
        raise ValueError(f"invalid fixture basename: {name!r}")
    return fixture_path(root, root / name, file=file)


@unittest.skipUnless(sys.platform == "linux", "fixture aliases require Linux")
class FixturePathTest(unittest.TestCase):
    def test_rejects_absolute_traversal_symlinks_and_hardlinks_before_writes(self):
        with tempfile.TemporaryDirectory(prefix="bdm-fence-") as tmp:
            root = Path(tmp).resolve()
            images = root / "images"
            images.mkdir()
            outside = root / "outside.png"
            outside.write_bytes(b"outside fixture images")
            good = images / "output.png"
            good.write_bytes(b"fixture output")
            (images / "escape.txt").symlink_to(outside)
            (images / "hard.png").hardlink_to(outside)
            (images / "directory").symlink_to(root, target_is_directory=True)
            for bad in (str(outside), "../outside.png", "escape.txt", "hard.png",
                        "directory/outside.png"):
                with self.subTest(bad=bad), self.assertRaises(ValueError):
                    fixture_child(images, bad, file=True)
            with self.assertRaises(ValueError):
                fixture_path(images, images / ".." / "outside.png", file=True)
            with self.assertRaises(ValueError):
                fixture_path(images, images / "directory")
            self.assertEqual(fixture_child(images, good.name, file=True), good)
            self.assertEqual(outside.read_bytes(), b"outside fixture images")


@unittest.skipUnless(sys.platform == "linux" and os.getenv("BDM_TEST_BIN"),
                     "Linux; set BDM_TEST_BIN to a trusted BDM binary")
class RecipeRuntime(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="bdm-resume-")
        self.addCleanup(directory.cleanup)
        self.root = root = Path(directory.name).resolve()
        self.library = root / "library"
        self.library.mkdir()
        self.output = root / "training"
        self.output.mkdir()
        self.db = root / "catalog.sqlite3"
        self.command = [Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True), "gallery_recipe",
                        "--catalog", self.db, "--library-root", self.library,
                        "--project-root", root, "--input", "-"]
        self.environment = dict(cwd=root, env={"HOME": str(root), "TMPDIR": str(root)})
        self.cli("init", {}, write=True)
        paths = []
        for i in range(16):
            source = root / f"{i}.png"
            source.write_bytes(fixture(i))
            paths.append(str(source))
        imported = self.cli("import_local", dict(paths=paths, collection="qa",
                                                  minimum_short_side=1, model="offline",
                                                  reason="synthetic test"), write=True)
        self.assertEqual(imported["imported_count"], len(paths))
        # Seed deterministic reviewed tags solely in this disposable catalog.
        self.originals = {}
        with closing(sqlite3.connect(self.db)) as db:
            for media_id, raw in db.execute("SELECT id,metadata FROM media ORDER BY id"):
                media = json.loads(raw)
                self.originals[media_id] = media["sha256"]
                tags = f"solid, fixture {media_id}"
                path = fixture_path(self.library, Path(media["path"]), file=True)
                fixture_path(self.library, path.with_suffix(".tags.txt"), file=True).write_text(
                    tags, encoding="utf-8")
                db.execute("UPDATE text_artifacts SET content=?,sha256=?,reviewed=1 "
                           "WHERE media_id=? AND is_current=1 AND kind='tags'",
                           (tags, hashlib.sha256(tags.encode()).hexdigest(), media_id))
            db.execute("UPDATE media SET keep=(id!=8)")
            db.commit()
        self.request = dict(action="inspect", all_kept=True, batch_size=1,
                            output=str(self.output), related=[[1, 8], [8, 16]],
                            recipe=dict(schema="bdm-dataset-recipe-v1", name="qa", version=1,
                                        seed=42, validation_basis_points=2000,
                                        caption_basis_points={"tags_only": 10000}))

    def cli(self, operation, payload, *, write=False, expect_error=False):
        command = self.command.copy()
        command[1] = operation
        if write:
            command.append("--allow-writes")
        result = subprocess.run(command, input=json.dumps(payload).encode(),
                                **self.environment, capture_output=True, timeout=60)
        self.assertEqual(result.returncode != 0, expect_error, (result.stdout, result.stderr))
        if not expect_error:
            return json.loads(result.stdout)

    def frozen_plan(self):
        preview = self.cli("gallery_recipe", self.request)
        # Free bytes legitimately decrease after the first shard, and are
        # not part of the signed-off immutable selection or package summary.
        free = preview.pop("available_bytes_at_preflight")
        if free is not None:
            self.assertIs(type(free), int)
            self.assertGreaterEqual(free, 0)
        return preview

    def test_training_bucket_projection_requires_opt_in_without_changing_frozen_plan(self):
        schema = json.loads(subprocess.check_output([self.command[0], "schema", "gallery_recipe"],
                                                    **self.environment, timeout=60))
        flag = schema["input_schema"]["properties"]["include_training_buckets"]
        self.assertEqual(flag["type"], "boolean")
        self.assertIs(flag["default"], False)

        preview = self.cli("gallery_recipe", self.request)
        self.assertNotIn("training_bucket_projection", preview)
        request = dict(self.request, include_training_buckets=True)
        projected = self.cli("gallery_recipe", request)
        tiers = projected.pop("training_bucket_projection")
        # Changing free space is not part of the approved plan.
        del projected["available_bytes_at_preflight"], preview["available_bytes_at_preflight"]
        self.assertEqual(projected, preview)
        self.assertFalse(list(self.output.iterdir()))
        self.assertEqual([tier["resolution"] for tier in tiers], [768, 1024, 1536, 2048])
        for tier in tiers:
            self.assertEqual(tier["unbucketed"], 0)
            self.assertEqual(tier["trainer_trimmed"], 0)
            bucket, = tier["bins"]
            self.assertEqual((bucket["width"], bucket["height"]), (768, 768))
            self.assertEqual(bucket["train"] + bucket["validation"], preview["planned"])
            self.assertEqual(bucket["validation"], preview["validation"])

        export = dict(request, action="export",
                      expected_selection_sha256=preview["selection_sha256"])
        result = self.cli("gallery_recipe", export, write=True)
        self.assertNotIn("training_bucket_projection", result["summary"])
        self.assertEqual(json.loads((self.output / "manifest.json").read_bytes())["summary"],
                         preview)

    def test_training_consumer_can_edit_a_shard_without_changing_managed_pixels_or_tags(self):
        preview = self.frozen_plan()
        self.cli("gallery_recipe", dict(self.request, action="export",
                 expected_selection_sha256=preview["selection_sha256"]), write=True)
        output = fixture_path(self.root, self.output)
        package = json.loads(fixture_child(output, "manifest.json", file=True).read_bytes())
        part = package["parts"][0]
        folder = fixture_child(output, f"part-{part['ordinal']:06}")
        snapshots = fixture_child(folder, "snapshot")
        receipt = fixture_child(snapshots, f"recipe-{part['receipt_sha256']}.json", file=True)
        sample, = json.loads(receipt.read_bytes())["samples"]
        media_id = sample["assignment"]["asset_id"]
        images = fixture_child(folder, "images")
        image = fixture_child(images, sample["image"], file=True)
        sidecar = fixture_path(images, image.with_suffix(".txt"), file=True)

        with closing(sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True)) as db:
            raw, = db.execute("SELECT metadata FROM media WHERE id=?", (media_id,)).fetchone()
        library = fixture_path(self.root, self.library)
        master = fixture_path(library, Path(json.loads(raw)["path"]), file=True)
        reviewed = fixture_path(library, master.with_suffix(".tags.txt"), file=True)
        original_tags = reviewed.read_bytes()
        self.assertEqual(hashlib.sha256(image.read_bytes()).hexdigest(), self.originals[media_id])
        self.assertEqual(sidecar.read_text(encoding="utf-8").strip(), original_tags.decode().strip())
        self.assertFalse(image.samefile(master))
        self.assertFalse(sidecar.samefile(reviewed))
        image.write_bytes(b"training-side replacement")
        sidecar.write_text("独立训练副本", encoding="utf-8")
        self.assertEqual(hashlib.sha256(master.read_bytes()).hexdigest(), self.originals[media_id])
        self.assertEqual(reviewed.read_bytes(), original_tags)

    def test_v317_process_kill_preserves_first_shard_and_resumes_without_leakage(self):
        preview = self.frozen_plan()
        self.assertEqual(preview["planned"], 15)
        self.assertFalse(list(self.output.iterdir()))
        request = dict(self.request, action="export",
                       expected_selection_sha256=preview["selection_sha256"])
        first = self.output / "part-000000" / "part.json"
        manifest = self.output / "manifest.json"
        with subprocess.Popen([*self.command, "--allow-writes"], stdin=subprocess.PIPE,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                              **self.environment) as worker:
            try:
                worker.stdin.write(json.dumps(request).encode())
                worker.stdin.close()
                deadline = time.monotonic() + 30
                while not first.exists():
                    self.assertIsNone(worker.poll(), "export exited before interruption")
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.001)
            finally:
                if worker.poll() is None:
                    worker.kill()
                self.assertLess(worker.wait(timeout=10), 0)
        self.assertFalse(manifest.exists())
        before = first.stat()
        changed = dict(request, related=[])
        self.cli("gallery_recipe", changed, write=True, expect_error=True)
        self.assertFalse(manifest.exists())
        self.assertEqual(self.frozen_plan(), preview)
        self.cli("gallery_recipe", request, write=True)
        self.assertTrue(os.path.samestat(before, first.stat()))
        self.assertEqual(before.st_mtime_ns, first.stat().st_mtime_ns)
        package = json.loads(manifest.read_bytes())
        self.assertEqual(package["summary"], preview)
        partitions = {}
        for part in package["parts"]:
            dest = self.output / f"part-{part['ordinal']:06}"
            receipt = dest / "snapshot" / f"recipe-{part['receipt_sha256']}.json"
            self.assertEqual(hashlib.sha256(receipt.read_bytes()).hexdigest(), part["receipt_sha256"])
            sample, = json.loads(receipt.read_bytes())["samples"]
            item = sample["assignment"]
            media_id = item["asset_id"]
            self.assertNotIn(media_id, partitions)
            partitions[media_id] = item["partition"]
            image = dest / "images" / sample["image"]
            self.assertEqual(hashlib.sha256(image.read_bytes()).hexdigest(), self.originals[media_id])
        self.assertEqual(set(partitions), set(self.originals) - {8})
        self.assertEqual(partitions[1], partitions[16])
        self.cli("gallery_recipe", request, write=True, expect_error=True)
        self.assertEqual(json.loads(manifest.read_bytes()), package)
