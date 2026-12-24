"""Synthetic BDM tag exports only. No network, catalog, torch or checkpoint required."""
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from PIL import Image

from scripts import artist_style as style
from scripts.artist_dataset_preflight import run as preflight


def sample(index, year):
    return {"post_id": index, "image": f"media_{index}.png", "danbooru_upload_year": year,
            "base_tags": ["@test", "blue sky"]}


class ClusterTests(unittest.TestCase):
    def test_artist_specific_threshold_is_visual_and_preserves_manual_override(self):
        import numpy as np
        rows = [sample(i, 2022 + i % 3) for i in range(9)]

        def choose(similarity):
            # Three groups merge just below the specified cosine.
            vectors = np.repeat(np.eye(3), 3, axis=0)
            vectors = np.column_stack([vectors * (1 - similarity)**.5, np.full(9, similarity**.5)])
            data, tree = style.hierarchy(rows, vectors)
            details = {}
            groups = style.cut_tree(rows, data, tree, None, 3, details)
            self.assertEqual(sorted(len(g["members"]) for g in groups), [3, 3, 3])
            choice = details["selection"]
            self.assertEqual(choice["mode"], "auto")
            self.assertEqual(choice["stability"], 1)
            self.assertEqual(choice["coverage"], 1)
            self.assertEqual(len(choice["vote_thresholds"]), 5)
            self.assertEqual(len(style.cut_tree(rows, data, tree, .1, 3)), 1)
            return choice["threshold"]

        low = choose(.20)
        high = choose(.70)
        self.assertGreater(high, low)
        for row in rows:
            row["danbooru_upload_year"] = 2026
        self.assertEqual(choose(.70), high)
        self.assertEqual(style.select_threshold(None, 3)["mode"], "fallback")
        _, tree = style.hierarchy(rows, [[1, 0]] * 9)
        self.assertEqual(style.select_threshold(tree, 3)["threshold"], .4)

    def test_stable_year_vote_follows_overlapping_branches_and_training_tags(self):
        import numpy as np
        rows = [sample(i, 2020 if i < 2 else 2025) for i in range(11)]
        tree = np.array([
            [0, 1, .1, 2], [2, 3, .1, 2], [4, 5, .1, 2], [6, 7, .1, 2],
            [8, 9, .1, 2], [10, 15, .2, 3], [12, 13, .3, 4],
            [11, 17, .595, 6], [14, 18, .61, 8], [16, 19, .9, 11],
        ])
        groups = style.cut_tree(rows, np.eye(11), tree, .4, 3)
        group = next(g for g in groups if len(g["members"]) == 6)
        self.assertEqual(group["stability"]["base_year"], 2020)
        self.assertEqual(group["style_year"], 2025)
        self.assertIn("year2025", group["members"][0]["training_tags"])
        self.assertLess(group["stability"]["agreement"], group["stability"]["membership"])
        self.assertEqual(sum(len(g["members"]) for g in groups), 11)

    def test_neighbours_cannot_import_an_absent_or_singleton_year(self):
        group = frozenset(range(4))
        parent = frozenset(range(5))
        current = (style.group_index([group], 2), {group: 2024})
        for year in (2025, 2026):
            neighbour = (style.group_index([parent], 2), {parent: year})
            winner, info = style.vote_year(group, {2024: 3, 2025: 1}, {2024: 5, 2025: 1, 2026: 6},
                                           [current] + [neighbour]*4)
            self.assertEqual(winner, 2024)
            self.assertEqual(info["agreement"], .2)

    def test_coverage_uses_full_artist_even_for_pending_groups(self):
        rows = [sample(i, y) for i, y in enumerate([2021]*3 + [2024]*8 + [2026])]
        # Five pairs from the busy year remain below the minimum size.
        import numpy as np
        data = [np.eye(6)[0]] * len(rows)
        for i in range(1, 6):
            rows.extend(sample(12 + 2*i + j, 2024) for j in range(2))
            data.extend([np.eye(6)[i]] * 2)
        groups = style.cluster(rows, data, .8, 3)
        self.assertEqual(groups[0]["style_tags"], ["year2021"])
        self.assertEqual(groups[0]["year_support"], {"in_group": 3, "in_artist": 3})
        self.assertEqual(groups[0]["members"][-1]["training_tags"], "@test, year2021, blue sky")
        self.assertTrue(all(g["year_support"] is None for g in groups[1:]))

    def test_year_smoothing_and_ties(self):
        choose = style.style_year
        self.assertEqual(choose({2021: 2, 2022: 6}, {2021: 2, 2022: 10}), 2022)
        self.assertEqual(choose({2021: 2, 2022: 1}, {2021: 100, 2022: 1}), 2021)
        self.assertEqual(choose({2021: 4, 2022: 2}, {2021: 12, 2022: 4}), 2021)
        self.assertEqual(choose({2021: 2, 2022: 2}, {2021: 4, 2022: 4}), 2022)

    def test_content_adjustment_is_partial_and_independent_of_years(self):
        import numpy as np
        rows = [sample(i, 2020+i) for i in range(4)]
        # Axes correspond to artist, style, and a character shared across styles.
        vectors = [[2, 1, 1], [2, -1, 1], [2, 1, -1], [2, -1, -1]]
        plain, _ = style.hierarchy(rows, vectors)
        for r in rows[:2]:
            r["content_cues"] = style.content_cues({"tag_string_character": "hero"})
        adjusted, _ = style.hierarchy(rows, vectors)
        self.assertLess(adjusted[0] @ adjusted[1], plain[0] @ plain[1])
        self.assertGreater(adjusted[0] @ adjusted[2], plain[0] @ plain[2])
        self.assertGreater(adjusted[0, 2], 0)
        for r in rows[:2]:
            r["danbooru_upload_year"] = 2026
            r["content_cues"] = style.content_cues({"tag_string_character": "hero",
                                                   "tag_string_copyright": "series",
                                                   "tag_string_general": "weapon"})
        np.testing.assert_allclose(style.hierarchy(rows, vectors)[0], adjusted)
        groups = style.cluster(rows, vectors, .4, 2)
        self.assertNotIn("content_cues", json.dumps(groups))

    def test_subject_cues_exclude_style_tags_and_ignore_unusable_evidence(self):
        import numpy as np
        cues = style.content_cues({"tag_string_general": "sky watercolor_(medium) backlighting",
                                   "tag_string_copyright": "original"})
        self.assertEqual(cues, (set(), {"sky"}))
        rows = [sample(i, 2020) for i in range(4)]
        for i, r in enumerate(rows):
            r["content_cues"] = ({"same", str(i)}, set())
        np.testing.assert_allclose(style.hierarchy(rows, np.eye(4))[0], np.eye(4))
        for r in rows[:2]:
            r["content_cues"] = cues
        # Equidistant works provide no evidence of a subject bias.
        np.testing.assert_allclose(style.hierarchy(rows, np.eye(4))[0], np.eye(4))
        np.testing.assert_allclose(style.hierarchy(rows, [[1, 0]]*4)[0], [[1, 0]]*4)

    def test_strength_follows_artist_and_channel_not_row_order(self):
        import numpy as np
        rows = [sample(i, 2025) for i in range(24)]
        for i, r in enumerate(rows):
            r["content_cues"] = ({"hero"} if i < 12 else set(), {"sky"} if i % 2 else set())
        by_hero = [[1., float(i >= 12)] for i in range(24)]
        by_sky = [[1., float(i % 2)] for i in range(24)]
        for features, active, other in [(by_hero, "identity", "subject"), (by_sky, "subject", "identity")]:
            info, reverse = {}, {}
            vectors, _ = style.hierarchy(rows, features, info)
            flipped, _ = style.hierarchy(rows[::-1], features[::-1], reverse)
            np.testing.assert_allclose(vectors, flipped[::-1], atol=1e-10)
            self.assertEqual(info, reverse)
            self.assertGreater(info[active]["strength"], 0)
            self.assertLess(info[active]["strength"], style.MAX_STRENGTH)
            self.assertEqual(info[other]["strength"], 0)
        small = {}
        style.hierarchy(rows[10:14], by_hero[10:14], small)
        self.assertLess(small["identity"]["strength"], style.MAX_STRENGTH / 4)

    def test_surface_and_patch_statistics_change_similarity_without_hue_labels(self):
        import numpy as np
        flat = Image.new("RGB", (128, 128), "white")
        stripes = Image.fromarray(np.tile(np.repeat(np.array([0, 255], dtype=np.uint8), 4), (128, 16)))
        smooth, lines = map(style.surface_stats, (flat, stripes))
        self.assertTrue(np.isfinite(lines).all())
        self.assertGreater(np.linalg.norm(smooth - lines), .1)
        np.testing.assert_allclose(lines, style.surface_stats(stripes.transpose(Image.Transpose.ROTATE_90)))
        rows = [sample(i, 2026) for i in range(4)]
        global_features = np.eye(4)
        for patches, surface in [([[1], [1], [0], [0]], [smooth]*4),
                                 ([None]*4, [smooth, smooth, lines, lines])]:
            features = [style.StyleFeatures(*parts) for parts in zip(global_features, patches, surface)]
            info = {}
            fused, _ = style.hierarchy(rows, features, info)
            np.testing.assert_allclose(np.linalg.norm(fused, axis=1), 1)
            self.assertGreater(fused[0] @ fused[1], fused[0] @ fused[2])
            self.assertEqual(info["patches"], style.PATCH_WEIGHT if patches[0] else 0)
            self.assertEqual(info["surface"], 0 if patches[0] else style.SURFACE_WEIGHT)
        invalid = [style.StyleFeatures(x, None, [np.nan]) for x in global_features]
        with self.assertRaises(ValueError):
            style.hierarchy(rows, invalid)

    def test_late_return_does_not_relabel_old_style(self):
        rows = [sample(i, y) for i, y in enumerate([2020, 2021, 2021, 2026, 2025, 2026, 2022])]
        groups = style.cluster(rows, [[1, 0]] * 4 + [[0, 1], [0, 2], [-1, 0]], 0.9, 2)
        self.assertEqual([g["style_year"] for g in groups], [2021, 2026, None])
        self.assertEqual(groups[0]["members"][3]["training_tags"], "@test, year2021, blue sky")
        self.assertEqual(groups[0]["members"][3]["danbooru_upload_year"], 2026)
        self.assertIsNone(groups[2]["members"][0]["training_tags"])

    def test_same_year_distinct_tags_and_stable_order(self):
        rows = [sample(i, 2026) for i in range(4)]
        groups = style.cluster(rows, [[1, 0], [0, 1], [1, 0], [0, 1]], 0.8, 2)
        self.assertEqual([g["style_tags"] for g in groups],
                         [["year2026", "style2026_1"], ["year2026", "style2026_2"]])

    def test_chain_cannot_merge_endpoints_and_singleton_is_pending(self):
        rows = [sample(i, 2025) for i in range(3)]
        result = style.cluster(rows, [[1, 0], [1, 1], [0, 1]], 0.65, 2)
        self.assertEqual([len(g["members"]) for g in result], [2, 1])
        single = style.cluster(rows[:1], [[1, 0]], 0.65, 2)
        self.assertIsNone(single[0]["style_year"])

    def test_invalid_features_fail_closed(self):
        for features in ([[0, 0]], [[float("nan"), 2]], [[float("inf")]], [], [[1], [1]]):
            with self.assertRaises(ValueError):
                style.cluster([sample(1, 2026)], features, 0.8, 2)


def fixture(root, index, artist, year):
    image = root / f"media_{index}.png"
    Image.new("RGB", (768, 768), (index, 100, 200)).save(image)
    text = image.with_suffix(".txt")
    text.write_text(f"@artist {artist}, year2020, @alice, blue sky", encoding="utf-8")
    post = {"provider": "danbooru", "id": index + 100, "file_ext": "png", "image_width": 768,
            "image_height": 768, "rating": "g", "is_deleted": False, "tag_string_artist": artist,
            "tag_string_character": "alice"}
    if year:
        post["created_at"] = f"{year}-06-01T00:00:00Z"
    return {"schema": "bdm-annotations-v1", "media_id": index, "image": image.name, "source": post,
            "image_sha256": style.digest(image), "exported_text_kind": "tags",
            "exported_text_sha256": style.digest(text)}


def write_index(root, rows):
    index = root / "annotations.jsonl"
    index.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
    metadata = root / ".bdm-manifests"
    metadata.mkdir(exist_ok=True)
    (metadata / "annotations-index.json").write_text(json.dumps({
        "schema": "bdm-annotation-index-receipt-v1", "sha256": style.digest(index)
    }), encoding="utf-8")


class SyntheticModel:
    metadata = {"model_type": "test"}

    def __init__(self, source, model_dir):
        pass

    def extract(self, root, rows):
        return [[1, 0] for _ in rows]


class WorkflowTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        self.root = base / "export"
        self.root.mkdir()
        self.args = SimpleNamespace(export=self.root, output=base / "result", artists=base / "artists.json",
                                    preflight=None, min_similarity=0.8, min_samples=2, write_training=False,
                                    kaloscope=None, model_dir=None)
        self.args.artists.write_text('{"verified_artist_tags":["test_one","two"]}', encoding="utf-8")
        self.rows = [fixture(self.root, i, a, y) for i, (a, y) in enumerate([
            ("test_one", 2025), ("test_one", 2026), ("two", 2026), ("test_one two", 2025),
            ("other", 2026), ("test_one", None), ("test_one", 2019), ("test_one", 2025),
        ], 1)]
        self.rows[-1]["exported_text_kind"] = "caption"
        write_index(self.root, self.rows[::-1])

    def test_artist_isolation_filtering_and_opt_in_export(self):
        before = {p: style.digest(p) for p in self.root.rglob("*") if p.is_file()}
        result = style.run(self.args, SyntheticModel)
        out = self.args.output
        self.assertEqual((result["proposed"], result["review"], result["skipped"]), (2, 1, 5))
        self.assertFalse((out / "train").exists())
        self.assertIn("year2026", (out / "timeline.html").read_text(encoding="utf-8"))
        self.assertTrue((out / "examples/media_1.png.jpg").is_file())
        with self.assertRaises(ValueError):
            style.run(self.args, SyntheticModel)
        self.args.output = out.parent / "with-training"
        self.args.write_training = True
        style.run(self.args, SyntheticModel)
        train = self.args.output / "train"
        self.assertEqual(len(list(train.iterdir())), 4)
        self.assertEqual((train / "media_1.txt").read_text(encoding="utf-8"),
                         "@test one, year2026, @alice, blue sky")
        self.assertEqual(style.digest(train / "media_1.png"), self.rows[0]["image_sha256"])
        self.assertEqual(before, {p: style.digest(p) for p in self.root.rglob("*") if p.is_file()})

    def test_preflight_join_includes_candidates_beyond_preview(self):
        import io
        posts = [dict(self.rows[0]["source"], id=i) for i in range(11)] + [
            dict(self.rows[0]["source"], id=106)]
        with patch("scripts.artist_dataset_preflight.urlopen", return_value=io.StringIO(json.dumps(posts))):
            report = preflight(["test_one"])
        self.assertEqual(len(report["artists"]["test_one"]["preview"]), 10)
        self.args.preflight = self.root.parent / "preflight.json"
        self.args.preflight.write_text(json.dumps(report), encoding="utf-8")
        self.assertEqual(style.run(self.args, SyntheticModel)["proposed"], 3)
        stage = style.read_json(self.args.output / "styles.json")["artists"]["test_one"][0]
        self.assertEqual(stage["members"][-1]["year_source"], "preflight")
        self.assertEqual(stage["style_year"], 2025)

    def test_tampering_and_path_escape_rejected_before_model_load(self):
        for name in ("annotations.jsonl", "media_1.txt", "media_2.png"):
            path = self.root / name
            previous = path.read_bytes()
            path.write_bytes(previous + b" ")
            with self.assertRaisesRegex(ValueError, "Unverified"):
                style.run(self.args, None)
            path.write_bytes(previous)
        self.rows[0]["image"] = "../media_1.png"
        write_index(self.root, self.rows)
        with self.assertRaisesRegex(ValueError, "flat"):
            style.run(self.args, None)
        self.assertFalse(self.args.output.exists())

    def test_wrong_provider_restricted_and_old_uploads_are_skipped(self):
        self.rows[0]["source"]["provider"] = "gelbooru"
        self.rows[1]["source"]["rating"] = "e"
        write_index(self.root, self.rows)
        groups, skipped, _ = style.read_export(self.root, {"test_one"}, {})
        self.assertFalse(groups)
        self.assertEqual(len(skipped), len(self.rows))

    def test_output_must_be_disjoint(self):
        self.args.output = self.root / "result"
        with self.assertRaisesRegex(ValueError, "outside"):
            style.run(self.args, None)


if __name__ == "__main__":
    unittest.main()
