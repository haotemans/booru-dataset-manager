"""Exercise the public offline QA CLI. All image bytes and judgments are synthetic."""
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib


SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "bdm_visual_eval.py"


def sample(n):
    def chunk(kind, payload):
        data = kind + payload
        return struct.pack(">I", len(payload)) + data + struct.pack(">I", zlib.crc32(data))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes((0, n & 255, n >> 8, 2)))) + chunk(b"IEND", b""))


def write(path, rows):
    path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")


def read(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


class Evaluation(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.images = self.root / "images"
        self.images.mkdir()
        self.gold = self.root / "gold.jsonl"
        self.results = self.root / "results.jsonl"

    def cli(self, action, *args, text="", fail=False):
        result = subprocess.run([sys.executable, SCRIPT, action, "--images", self.images,
                                 "--gold", self.gold, *args], input=text.encode(),
                                capture_output=True, timeout=15)
        self.assertEqual(result.returncode, 2 if fail else 0, result)
        if fail:
            self.assertFalse(result.stdout)
            return json.loads(result.stderr.splitlines()[-1])
        return json.loads(result.stdout)

    def prepare(self, count=1):
        for n in range(count):
            (self.images / f"图 {n}.png").write_bytes(sample(n))
        self.assertEqual(self.cli("prepare", "--kind", "synthetic")["prepared"], count)
        return read(self.gold)

    def score(self, *args, fail=False):
        return self.cli("score", "--observations", self.results, *args, fail=fail)

    def test_intervals_confidence_and_sample_kinds(self):
        rows = self.prepare(2)
        for row in rows:
            row.update(decision="keep", groups=["ordinary_illustration"], watermark=False)
        write(self.gold, rows)
        results = [dict(image_sha256=row["image_sha256"], decision="reject", confidence=1.0,
                        watermark=False, sample_kind="synthetic") for row in rows]
        write(self.results, results)
        report = self.score()
        self.assertEqual(report["v3_groups"]["ordinary_illustration"]["missing"], 98)
        self.assertEqual(report["wilson95"]["premium_recall"][0], 0)
        self.assertAlmostEqual(report["wilson95"]["premium_recall"][1], 0.657619772, places=7)
        self.assertEqual(report["wilson95"]["watermark_accuracy"][1], 1)
        self.assertIsNone(report["wilson95"]["person_recall"])
        diagnostic = report["confidence_diagnostic"]
        self.assertFalse(diagnostic["automatic_policy_change"])
        self.assertEqual(diagnostic["bins"][0]["bin_lower"], .9)
        self.assertEqual(diagnostic["bins"][0]["agreement"]["rate"], 0)
        for bad in [dict(sample_kind="authorized_test_images"), dict(confidence=1.01),
                    dict(confidence=True), dict(decision=None)]:
            write(self.results, [{**results[0], **bad}])
            self.score(fail=True)

    def test_swapped_variants_and_crop_quality(self):
        row, = self.prepare()
        sha, crop = row["image_sha256"], "a"*64
        left = dict(bbox_1000_xyxy=[0, 0, 500, 1000], character_tag="base",
                    variant_tag="rain", tags=["hood"])
        right = dict(bbox_1000_xyxy=[500, 0, 1000, 1000], character_tag="base",
                     variant_tag="formal", tags=["tie"])
        row.update(instances=[left, right], accepted_crop_sha256=[sha, crop],
                   improved_crop_sha256=[crop])
        write(self.gold, [row])
        result = dict(image_sha256=sha, instances=[
            dict(left, tags=["tie"], variant_tag="formal"),
            dict(right, tags=["hood"], variant_tag="rain")], crop_sha256=sha)
        write(self.results, [result])
        rates = self.score()["rates"]
        for key in ("person_count_accuracy", "identity_accuracy", "instance_attribute_omission",
                    "suspected_attribute_transfer", "crop_acceptance"):
            self.assertEqual(rates[key]["rate"], 1)
        self.assertEqual(rates["variant_accuracy"]["rate"], 0)
        self.assertEqual(rates["crop_improvement"]["rate"], 0)
        write(self.results, [dict(result, crop_sha256=crop)])
        self.assertEqual(self.score()["rates"]["crop_improvement"]["rate"], 1)
        write(self.gold, [dict(row, improved_crop_sha256=[sha])])
        self.score(fail=True)

    def test_independent_edit_judgment_requires_unchanged_images_and_instructions(self):
        package = self.images / ("edit-" + "a"*64)
        package.mkdir()
        row = dict(schema="bdm-edit-pair-v1", instruction_short="Tint.", instruction_long="Add tint.",
                   review=dict(model="private-model", reviewer="previous"))
        for index, side in enumerate(("source", "target")):
            row[side] = side+".png"
            (package / row[side]).write_bytes(sample(index))
            row[side+"_sha256"] = hashlib.sha256(sample(index)).hexdigest()
        manifest = package / "edit_pairs.jsonl"
        write(manifest, [row])

        def run(command, fail=False):
            proc = subprocess.run([sys.executable, SCRIPT, command, "--kind", "synthetic",
                                   "--gold", self.gold, "--packages", self.images],
                                  capture_output=True, timeout=15)
            self.assertEqual(proc.returncode, 2 if fail else 0, proc.stderr)
            return json.loads(proc.stderr if fail else proc.stdout)

        self.assertEqual(run("edit-blind")["prepared"], 1)
        self.assertNotIn(b"private-model", self.gold.read_bytes())
        run("edit-blind", fail=True)
        self.assertIsNone(run("edit-score")["instruction_accuracy"]["rate"])
        entry, = read(self.gold)
        write(self.gold, [dict(entry, instruction_correct=True)])
        self.assertEqual(run("edit-score")["instruction_accuracy"]["numerator"], 1)
        write(manifest, [dict(row, instruction_long="Changed.")])
        run("edit-score", fail=True)
        write(manifest, [row])
        (package / "source.png").write_bytes(sample(3))
        run("edit-score", fail=True)

    def test_label_keeps_previous_gold_and_cannot_retarget_images(self):
        rows = self.prepare(2)
        previous = self.gold.read_bytes()
        marked = self.root / "marked.jsonl"
        summary = self.cli("label", "--save-as", marked,
                           text='{"decision":"keep","groups":["expression_sheet"]}\nq\n')
        self.assertEqual(summary["updated"], 1)
        self.assertEqual(read(marked), [{**rows[0], "decision": "keep", "groups": ["expression_sheet"]}, rows[1]])
        self.cli("label", "--save-as", marked, text="q\n", fail=True)
        self.cli("label", "--save-as", self.root / "other",
                 text='{"image":"escape.png"}\n', fail=True)
        self.assertEqual(previous, self.gold.read_bytes())

    def test_decision_matrix_deferred_unknown_and_special_purpose(self):
        rows = self.prepare(6)
        for row, decision in zip(rows, ["keep", "keep", "reject", "reject", "defer", "keep"]):
            row.update(decision=decision, groups=["comic"])
        rows[0].update(watermark=True, eligible_for=["text_to_image", "contact_sheet"])
        rows[1].update(watermark=False, eligible_for=[])
        rows[2].update(watermark=True, eligible_for=["editing"])
        write(self.gold, rows)
        sha = [row["image_sha256"] for row in rows]
        write(self.results, [
            {"assessment_saved": True, "status": "ok", "assessment": {
                "image_sha256": sha[0], "stage": "final", "decision": "keep",
                "curation": {"watermarks": [{"kind": "signature", "impact": "retained", "bbox": [0, 0, 10, 10]}]},
                "curation_route": {"eligible_for": ["foundation", "contact_sheet"]}}},
            {"image_sha256": sha[1], "stage": "final", "decision": "reject",
             "curation": {"watermarks": [{"kind": "logo", "impact": "edge_crop", "bbox": [0, 0, 10, 10]}]},
             "curation_route": {"eligible_for": ["editing"]}},
            {"image_sha256": sha[2], "decision": "keep", "watermark": None},
            {"image_sha256": sha[3], "decision": "defer"},
            {"image_sha256": sha[4], "decision": "defer"},
        ])
        report = self.score()
        self.assertFalse(report["host_execution_verified"])
        self.assertFalse(report["human_provenance_verified"])
        self.assertEqual(report["sample_kind"], "synthetic")
        self.assertEqual(report["observed_images"], 5)
        self.assertEqual(report["groups"]["comic"]["missing"], 44)
        self.assertEqual(report["coverage"]["watermark"]["missing_result"], 1)
        self.assertEqual(report["confusion"]["keep:unknown"], 1)
        self.assertIn(sha[5], report["review_by_image_sha256"])
        for name, num, den in [("premium_precision", 1, 2), ("premium_recall", 1, 3),
                               ("false_keep", 1, 2), ("false_reject_recommendation", 1, 2),
                               ("unknown_decision", 1, 6), ("deferred", 2, 6),
                               ("watermark_precision", 1, 2), ("watermark_recall", 1, 2),
                               ("special_use_recall", 1, 2), ("special_use_precision", 1, 2)]:
            self.assertEqual(report["rates"][name], dict(numerator=num, denominator=den, rate=num/den))
        self.assertIsNone(report["rates"]["crop_acceptance"]["rate"])

    def test_feedback_does_not_score_human_correction_as_model_result(self):
        row, = self.prepare()
        row["decision"] = "keep"
        write(self.gold, [row])
        feedback = dict(image_sha256=row["image_sha256"], original_decision="reject", media_id=7,
                        human_decision="keep")
        page = dict(curation_queue="feedback", images=[
            dict(id=7, sha256=row["image_sha256"], stage="final", decision="keep", human_override=feedback)])
        write(self.results, [page])
        self.assertEqual(self.score()["rates"]["false_reject_recommendation"]["rate"], 1)
        feedback["media_id"] = 8
        write(self.results, [page])
        self.score(fail=True)

    def test_coordinate_bound_attributes_and_crop_native_sha(self):
        row, = self.prepare()
        left = dict(bbox_1000_xyxy=[0, 0, 500, 1000], character_tag="hero",
                    variant_tag="blue", tags=["coat", "blue"])
        right = dict(bbox_1000_xyxy=[500, 0, 1000, 1000], character_tag="hero",
                     variant_tag="white", tags=["dress", "white"])
        sha = row["image_sha256"]
        row.update(instances=[left, right], accepted_crop_sha256=[sha, "a"*64])
        write(self.gold, [row])
        crop = self.root / "crop.jsonl"
        write(crop, [dict(image_sha256=sha, crop_sha256="a"*64)])
        details = dict(image_sha256=sha, training=dict(instances=[right, left]))
        native = dict(schema="bdm-annotations-v1", source_current_sha256=sha, image_sha256=sha,
                      coordinate_sha256=sha, annotation_matches_source_current=True, annotation_details=details)
        write(self.results, [native])
        scores = self.score(crop)["rates"]
        self.assertEqual(scores["attribute_binding_accuracy"]["rate"], 1)
        self.assertEqual(scores["crop_acceptance"]["rate"], 1)
        details["training"]["instances"] = [
            dict(right, bbox_1000_xyxy=left["bbox_1000_xyxy"]),
            dict(left, bbox_1000_xyxy=right["bbox_1000_xyxy"])]
        write(self.results, [dict(view="current", sha256=sha, annotation_details=details)])
        report = self.score()
        self.assertEqual(report["rates"]["identity_accuracy"]["rate"], 1)
        self.assertEqual(report["rates"]["attribute_binding_accuracy"]["rate"], 0)
        self.assertEqual(report["review_by_image_sha256"][sha], ["binding", "crop"])
        native["coordinate_sha256"] = "b" * 64
        write(self.results, [native])
        self.score(fail=True)

    def test_only_one_prediction_can_cover_two_people_and_wrong_identity_fails(self):
        row, = self.prepare()
        row["instances"] = [dict(bbox_1000_xyxy=[x, 0, x+500, 1000], character_tag="hero") for x in (0, 500)]
        write(self.gold, [row])
        write(self.results, [dict(image_sha256=row["image_sha256"],
                                  instances=[dict(bbox_1000_xyxy=[0, 0, 1000, 1000], character_tag="heron")])])
        rates = self.score()["rates"]
        self.assertEqual(rates["identity_accuracy"]["rate"], 0)
        self.assertEqual(rates["person_recall"]["rate"], .5)

    def test_overlap_reassignment_and_recycle_restore(self):
        row, = self.prepare()
        def subject(x, who):
            return dict(bbox_1000_xyxy=[x, 0, x+500, 1000], character_tag=who)
        row.update(instances=[subject(100, "left"), subject(300, "right")], decision="keep")
        write(self.gold, [row])
        write(self.results, [
            dict(image_sha256=row["image_sha256"], instances=[subject(140, "right"), subject(0, "left")]),
            dict(image_sha256=row["image_sha256"], stage="final", decision="defer", assessed_decision="reject"),
        ])
        rates = self.score()["rates"]
        self.assertEqual(rates["identity_accuracy"]["rate"], 1)
        self.assertEqual(rates["person_recall"]["rate"], 1)
        self.assertEqual(rates["false_reject_recommendation"]["rate"], 1)

    def test_stale_duplicate_missing_and_unsafe_inputs(self):
        row, = self.prepare()
        sha = row["image_sha256"]
        primary = dict(image_sha256=sha, decision="keep")
        for bad in [[primary, primary], [dict(primary, stage="preliminary")],
                    [dict(primary, image_sha256="a"*64)], [dict(primary, watermark=1)],
                    [dict(primary, stage="final", curation={"watermarks": [False]})],
                    [dict(primary, stage="final", curation={"watermarks": [{}]})],
                    [dict(primary, instances=[{"bbox_1000_xyxy": [0, 0, 1001, 99]}])],
                    [dict(view="current", sha256=sha, annotation_details={"image_sha256": "c"*64})]]:
            write(self.results, bad)
            self.score(fail=True)
        self.results.write_text('{"decision":"keep","decision":"reject"}\n')
        self.assertEqual(self.score(fail=True)["error"], "duplicate JSON key")
        write(self.results, [primary])
        write(self.gold, [dict(row, image="../private.png")])
        self.score(fail=True)
        write(self.gold, [row])
        (self.images / row["image"]).write_bytes(sample(11))
        self.score(fail=True)

    def test_empty_results_are_unknown_not_success(self):
        row, = self.prepare()
        row.update(watermark=True, decision="reject")
        write(self.gold, [row])
        write(self.results, [])
        result = self.score()
        self.assertIsNone(result["rates"]["false_keep"]["rate"])
        self.assertEqual(result["rates"]["unknown_decision"]["rate"], 1)
        self.assertEqual(result["coverage"]["watermark"]["missing_result"], 1)
        self.assertIsNone(result["rates"]["watermark_precision"]["rate"])

    def test_all_v2_sample_buckets_fit_and_keep_independent_counts(self):
        targets = dict(premium_illustration=100, low_completion=50, comic=50, high_quality_comic=30,
                       expression_sheet=30, edge_watermark=50, complex_watermark=30,
                       multi_character_variant=50, expression_variation=40, outfit_variation=40,
                       oversize_or_extreme=30)
        rows = self.prepare(sum(targets.values()))
        for row, label in zip(rows, [k for k, n in targets.items() for _ in range(n)]):
            row["groups"] = [label]
            row["decision"] = "defer"
        write(self.gold, rows)
        write(self.results, [dict(image_sha256=row["image_sha256"], decision="defer") for row in rows])
        result = self.score()
        self.assertEqual(result["observed_images"], sum(targets.values()))
        self.assertEqual(result["labeled_images"], sum(targets.values()))
        self.assertEqual({k: v["samples"] for k, v in result["groups"].items()}, targets)
        self.assertTrue(all(item["missing"] == 0 for item in result["groups"].values()))
        self.assertIsNone(result["rates"]["premium_recall"]["rate"])

    def test_duplicate_sample_or_link_not_imported(self):
        (self.images / "a.png").write_bytes(sample(1))
        (self.images / "b.png").write_bytes(sample(1))
        self.cli("prepare", "--kind", "synthetic", fail=True)
        self.assertFalse(self.gold.exists())
        (self.images / "b.png").unlink()
        try:
            (self.images / "link.png").symlink_to(self.images / "a.png")
        except OSError:
            self.skipTest("host does not allow symlinks")
        self.cli("prepare", "--kind", "synthetic", fail=True)
        self.assertFalse(self.gold.exists())
