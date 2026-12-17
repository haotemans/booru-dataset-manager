"""BDM_TEST_BIN=<trusted CLI> python3 tests/test_mixed_import_runtime.py -v

Synthetic Linux filesystem; import_local is the *source-preserving* contract.
The conflicting TXT pairs are ground truth, not a claim of CLI text detection.
"""
from collections import Counter
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib


def png(index):
    # Small, unique RGB originals; not a proxy for training-resolution decoding.
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    rows = (b"\0" + index.to_bytes(3, "big") * 32) * 32
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", 32, 32, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def batches(paths):
    for start in range(0, len(paths), 64):
        yield [str(path) for path in paths[start:start + 64]]


def snapshot(directory):
    return {p: sha256(p.read_bytes()).hexdigest() for p in directory.rglob("*") if p.is_file()}


@unittest.skipUnless(sys.platform == "linux" and os.getenv("BDM_TEST_BIN"),
                     "Linux; set BDM_TEST_BIN to a trusted BDM CLI")
class MixedImport(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="bdm-mixed-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.library = self.root / "library"
        self.library.mkdir()
        self.db = self.root / "catalog.sqlite3"
        self.binary = Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True)
        self.call("init", {})

    def call(self, op, args):
        command = [self.binary, op, "--catalog", self.db, "--project-root", self.root,
                   "--library-root", self.library, "--input", "-", "--allow-writes"]
        result = subprocess.run(command, input=json.dumps(args).encode(), cwd=self.root,
                                env={"HOME": str(self.root), "TMPDIR": str(self.root)},
                                capture_output=True, timeout=90)
        self.assertEqual(result.returncode, 0, (result.stdout[:500], result.stderr[:500]))
        return json.loads(result.stdout)

    def query(self, sql, *values):
        with closing(sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True)) as db:
            return db.execute(sql, values).fetchall()

    def test_mixed_preview_replay_and_independent_captions(self):
        sources = self.root / "素材 目录"
        sources.mkdir()
        seed, incoming = [], []
        for index in range(1000):
            data = png(index) if index < 980 else b"bad PNG"
            caption = f"原文 {index}"
            if index < 130:
                prior = sources / f"旧 {index}.png"
                prior.write_bytes(data)
                prior.with_suffix(".txt").write_text(caption, encoding="utf-8")
                seed.append(prior)
                if index >= 100:
                    caption = f"不同说明 {index}"
            image = sources / f"新 {index}.png"
            image.write_bytes(data)
            if index < 930:
                image.with_suffix(".txt").write_text(caption, encoding="utf-8")
            incoming.append(image)

        inputs = snapshot(sources)
        conflicts = sum(inputs[p.with_suffix(".txt")] != inputs[q.with_suffix(".txt")]
                        for p, q in zip(seed, incoming))
        self.assertEqual(conflicts, 30)
        args = dict(collection="本地素材", model="offline", minimum_short_side=1, reason="fixture")
        for batch in batches(seed):
            receipt = self.call("import_local", dict(args, paths=batch))
            self.assertEqual(receipt["imported_count"], len(batch))
            args.pop("collection", None)
            args["collection_id"] = receipt["collection_id"]

        before = snapshot(self.library)
        read_ids = "SELECT media_id FROM collection_media WHERE collection_id=? ORDER BY media_id"
        seed_ids = self.query(read_ids, args["collection_id"])
        self.assertEqual(len(seed_ids), 130)
        plans = []
        statuses = Counter()
        for batch in batches(incoming[:980]):
            preview = self.call("import_local", dict(args, paths=batch, dry_run=True))
            self.assertTrue(preview["can_import"])
            items = preview["plan"]["items"]
            self.assertEqual([item["path"] for item in items], batch)
            for item in items:
                path = Path(item["path"])
                self.assertEqual(item["source_sha256"], inputs[path])
                self.assertEqual(item["txt_present"], path.with_suffix(".txt") in inputs)
                statuses[item["status"], item["txt_present"]] += 1
            plans.append(dict(args, paths=batch, expected_plan_sha256=preview["plan_sha256"]))
        self.assertEqual(statuses, {("managed_duplicate", True): 130, ("new", True): 800,
                                    ("new", False): 50})
        bad = self.call("import_local", dict(args, paths=list(map(str, incoming[980:])), dry_run=True))
        self.assertFalse(bad["can_import"])
        self.assertIsNone(bad["plan_sha256"])
        self.assertEqual([item["status"] for item in bad["plan"]["items"]], ["invalid_image"] * 20)
        self.assertEqual(self.query(read_ids, args["collection_id"]), seed_ids)
        self.assertEqual(snapshot(self.library), before)
        self.assertEqual(snapshot(sources), inputs)

        created = reused = 0
        for payload in plans:
            result = self.call("import_local", payload)
            self.assertFalse(result["txt_imported"])
            self.assertEqual(result["source_cleanup"], "disabled")
            created += result["imported_count"]
            reused += result["duplicate_count"]
        self.assertEqual((created, reused), (850, 130))
        managed = snapshot(self.library)
        for batch in batches(incoming[:980]):
            replay = self.call("import_local", dict(args, paths=batch))
            self.assertEqual((replay["imported_count"], replay["duplicate_count"]), (0, len(batch)))

        rows = self.query("SELECT id,metadata FROM media ORDER BY id")
        self.assertEqual(len(rows), 980)
        self.assertEqual(self.query(read_ids, args["collection_id"]), [(i,) for i, _ in rows])
        expected = {inputs[path] for path in incoming[:980]}
        originals = {p for p in self.library.rglob("original.png")}
        self.assertEqual(len(originals), 980)
        self.assertEqual({managed[p] for p in originals}, expected)
        for _, raw in rows:
            media = json.loads(raw)
            original = Path(media["path"])
            self.assertIn(original, originals)
            self.assertEqual(original.stat().st_nlink, 1)
            self.assertEqual(managed[original], media["sha256"])
        self.check_datasets(rows[0][0], managed)
        self.assertEqual(snapshot(self.library), managed)
        self.assertEqual(snapshot(sources), inputs)
        self.assertEqual(self.query("PRAGMA quick_check"), [("ok",)])
        self.assertEqual(self.query("PRAGMA foreign_key_check"), [])
        print(json.dumps(dict(new=created, reused=reused, damaged=20, missing_txt=50,
                              fixture_conflicts=conflicts, replayed=980, unchanged_inputs=len(inputs),
                              originals=len(originals), datasets=100, captions=4,
                              original_bytes=sum(p.stat().st_size for p in originals),
                              allocated_bytes=sum(p.stat().st_blocks * 512 for p in originals))))

    def check_datasets(self, media_id, managed):
        def dataset(**kwargs):
            return self.call("dataset", kwargs)

        first = dataset(action="create", metadata={"name": "训练集"})["dataset_id"]
        dataset(action="members", expected_revision=1, dataset_id=first, add=[media_id])
        ids = [first]
        for n in range(1, 100):
            copy = dataset(action="copy", dataset_id=first, expected_revision=2, name=f"训练集 {n}")
            ids.append(copy["dataset_id"])
        members = "SELECT dataset_id FROM virtual_dataset_members WHERE media_id=?"
        self.assertCountEqual(self.query(members, media_id), [(i,) for i in ids])
        self.assertEqual(snapshot(self.library), managed)
        changes = []
        for i, content in zip(ids, ["角色", "画师", "概念", "基础"]):
            args = dict(dataset_id=i, media_id=media_id, kind="caption")
            view = dataset(action="member_text", **args)
            self.assertEqual(view["mode"], "inherit")
            dataset(action="set_member_text", **args, text=dict(mode="custom", content=content),
                    expected_revision=view["revision"], expected_text_revision=view["text_revision"])
            changes.append((args, content))
        other = dataset(action="member_text", dataset_id=ids[-1], media_id=media_id, kind="caption")
        self.assertEqual(other["mode"], "inherit")
        dataset(action="delete", dataset_id=ids[-1], expected_revision=other["revision"])
        self.assertCountEqual(self.query(members, media_id), [(i,) for i in ids[:-1]])
        for args, content in changes:
            self.assertEqual(dataset(action="member_text", **args)["effective_text"], content)


if __name__ == "__main__":
    unittest.main()
