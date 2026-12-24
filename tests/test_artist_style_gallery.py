"""Exercise the gallery path against only a disposable, synthetic BDM catalog."""
import json
from pathlib import Path
import sqlite3
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from PIL import Image

from scripts import artist_style_gallery as gallery


class MockEncoder:
    metadata = {"model_type": "test"}

    def __init__(self, *_):
        pass

    def vector(self, image):
        return [1, 0] if image.getpixel((0, 0))[0] else [0, 1]


class GalleryTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name).resolve()
        self.args = SimpleNamespace(catalog=root / "catalog.sqlite3", library_root=root / "library",
                                    artist="test", min_similarity=.4, min_samples=2, lookup_years=False,
                                    preflight=None, output=root / "report", kaloscope=None, model_dir=None)
        self.args.library_root.mkdir()
        db = sqlite3.connect(self.args.catalog)
        try:
            db.execute("create table media(id integer primary key, keep integer, metadata text)")
            for i in range(1, 10):
                image = self.args.library_root / f"{i}.png"
                Image.new("RGB", (768, 768), (i if i <= 2 else 0, i, 25)).save(image)
                post = dict(id=i+100, tag_string_artist="test", rating="g", image_width=768,
                            image_height=768, file_ext="png", created_at=f"202{i % 3}-06-08T00:00:00Z")
                if i == 1:
                    del post["created_at"]
                elif i == 5:
                    post["tag_string_artist"] = "test second"
                elif i == 6:
                    post["provider"] = "gelbooru"
                elif i == 7:
                    post["rating"] = "s"
                elif i == 8:
                    post["created_at"] = "2017-08-01"
                if i <= 2:
                    post["tag_string_character"] = "private_character"
                record = dict(post=post, path=str(image), sha256=gallery.style.digest(image))
                db.execute("insert into media values(?,?,?)", (i, i != 9, json.dumps(record)))
            db.commit()
        finally:
            db.close()

    def test_legacy_and_modern_artworks_render_offline_without_training_text(self):
        digest = gallery.style.digest(self.args.catalog)
        self.args.preflight = self.args.catalog.with_suffix(".json")
        self.args.preflight.write_text('{"artists":{"test":{"candidate_years":{"101":2026}}}}')
        messages = []
        with patch.object(gallery.preflight, "run", side_effect=AssertionError):
            result = gallery.run(self.args, messages.append, MockEncoder)
        self.assertEqual((result["images"], result["groups"], result["skipped"]), (4, 2, 1))
        self.assertEqual(gallery.style.digest(self.args.catalog), digest)
        output = self.args.output
        self.assertEqual(len(list((output / "examples").glob("*.jpg"))), 4)
        self.assertFalse((output / "train").exists())
        report = json.loads((output / "styles.json").read_bytes())
        self.assertEqual(len(report["branches"]), 3)
        self.assertEqual(sorted(b[4] for b in report["branches"][:2]), [2021, 2026])
        self.assertEqual(report["policy"]["style_year"], "stable_coverage_vote")
        self.assertEqual(report["adjustments"]["test"]["selection"]["mode"], "manual")
        self.assertEqual(report["policy"]["content_adjustment"], "adaptive_artist_ridge")
        self.assertGreater(report["adjustments"]["test"]["identity"]["strength"], 0)
        self.assertEqual(report["adjustments"]["test"]["subject"]["strength"], 0)
        self.assertEqual(report["artists"]["test"][-1]["style_tags"], ["year2026"])
        html = (output / "timeline.html").read_text(encoding="utf-8")
        self.assertNotIn("__BDM_DATA__", html)
        self.assertNotIn("training_tags", html)
        self.assertNotIn("private_character", html)
        self.assertNotIn(self.args.library_root.name + "/", html)
        with self.assertRaises(ValueError):
            gallery.run(self.args, messages.append, MockEncoder)

    def test_gallery_auto_threshold_and_boundary_votes(self):
        self.args.min_similarity = None
        self.args.preflight = self.args.catalog.with_suffix(".json")
        self.args.preflight.write_text('{"artists":{"test":{"candidate_years":{"101":2026}}}}')
        summary = gallery.run(self.args, lambda _: None, MockEncoder)
        report = json.loads((self.args.output / "styles.json").read_bytes())
        choice = report["adjustments"]["test"]["selection"]
        self.assertEqual(choice["mode"], "auto")
        self.assertEqual(choice["threshold"], summary["threshold"])
        self.assertEqual(summary["threshold"], report["policy"]["min_similarity"])
        self.assertEqual(report["artists"]["test"][0]["stability"]["agreement"], 1)
        rows = [dict(post_id=i, image=str(i), base_tags=["@test"], danbooru_upload_year=2024)
                for i in range(4)]
        for threshold in (0, 1):
            result = gallery.report_data("test", rows, [], [[1, 0]]*4, {}, threshold, 2)
            self.assertEqual(len(result["adjustments"]["test"]["selection"]["vote_thresholds"]), 3)
            self.assertEqual(result["artists"]["test"][0]["stability"]["membership"], 1)

    def test_lookup_only_queries_artist_on_opt_in(self):
        report = {"artists": {"test": {"candidate_years": {"101": 2026}}}}
        with patch.object(gallery.preflight, "run", return_value=report) as lookup:
            args = self.args
            rows, _, _ = gallery.candidates(args.catalog, args.library_root, "test", {}, False)
            self.assertEqual(len(rows), 3)
            lookup.assert_not_called()
            rows, _, _ = gallery.candidates(args.catalog, args.library_root, "test", {}, True)
            self.assertEqual(len(rows), 4)
            lookup.assert_called_once_with(["test"], max_posts=2000)

    def test_known_legacy_year_outside_window_is_preserved_as_a_skip(self):
        years = gallery.upload_years({"artists": {"test": {
            "candidate_years": {}, "outside_window_years": {"101": 2019}
        }}}, "test")
        args = self.args
        _, _, skipped = gallery.candidates(args.catalog, args.library_root, "test", years, False)
        self.assertIn({"media_id": 1, "reason": "outside_upload_date_window",
                       "danbooru_upload_year": 2019}, skipped)

    def test_tamper_or_path_escape_leaves_no_report(self):
        with self.assertRaisesRegex(ValueError, "目录内"):
            gallery.candidates(self.args.catalog, self.args.library_root / "2.png", "test", {}, False)
        (self.args.library_root / "2.png").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "已变更"):
            gallery.run(self.args, lambda _: None, MockEncoder)
        self.assertFalse(self.args.output.exists())


if __name__ == "__main__":
    unittest.main()
