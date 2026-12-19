"""Independent scratch capacity oracle tests, no product or real Windows claims."""
import importlib.util
from pathlib import Path
import tempfile
import unittest


spec = importlib.util.spec_from_file_location(
    "capacity", Path(__file__).resolve().parents[1] / "scripts" / "qa_v61_scratch_capacity.py"
)
qa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qa)


class CapacityTests(unittest.TestCase):
    def test_live_same_volume_retained_then_confirmed_fresh_pair(self):
        with tempfile.TemporaryDirectory(prefix="bdm-qa-cap-control-") as base:
            marker = Path(base) / "protected-unrelated.txt"
            marker.write_bytes(b"never delete this")
            retained = qa.run(base, base, confirmed=False)
            for name in (qa.MEDIA, qa.TEXT):
                self.assertTrue((Path(retained["source_dir"]) / name).is_file())
            self.assertEqual("not_eligible_source_retained", retained["comparison"]["attributed_synthetic_source_release"])
            confirmed = qa.run(base, base, confirmed=True)
            self.assertFalse(list(Path(confirmed["source_dir"]).iterdir()))
            self.assertEqual("same_volume", confirmed["comparison"]["topology"])
            self.assertTrue(confirmed["comparison"]["same_volume_delta_must_not_be_summed"])
            self.assertEqual(qa.CAPTION, (Path(confirmed["target_dir"]) / qa.TEXT).read_bytes())
            self.assertEqual(b"never delete this", marker.read_bytes())
            receipt = confirmed["target_pair_after_reopen"]
            self.assertEqual(
                receipt["media_sha256"], retained["target_pair_after_reopen"]["media_sha256"]
            )
            self.assertEqual(
                receipt["caption_sha256"], retained["target_pair_after_reopen"]["caption_sha256"]
            )

    def test_distinguishes_cross_volume_physical_and_available_and_refuses_volume_change(self):
        n = 12 * 1024 * 1024
        def stage(source, target, quota, target_id="rootB"):
            return {
                "source": {"volume": "rootA", "physical_free_bytes": source, "caller_available_bytes": quota},
                "target": {"volume": target_id, "physical_free_bytes": target, "caller_available_bytes": target},
            }
        before, copied, final = stage(n * 2, n * 4, 1), stage(n * 2, n * 3, 1), stage(n * 3, n * 3, 1)
        checked = qa.compare(before, copied, final, confirmed=True, bytes_written=n)
        self.assertEqual("cross_volume", checked["topology"])
        self.assertEqual("consistent_free_space_delta_on_scratch", checked["attributed_synthetic_source_release"])
        self.assertEqual(n, checked["phases_bytes"]["cleanup"]["source"]["physical_free_bytes"])
        self.assertEqual(0, checked["phases_bytes"]["cleanup"]["source"]["caller_available_bytes"])
        self.assertEqual(-n, checked["phases_bytes"]["net"]["target"]["physical_free_bytes"])
        self.assertEqual(
            "not_eligible_source_retained",
            qa.compare(before, copied, final, confirmed=False, bytes_written=n)["attributed_synthetic_source_release"],
        )
        self.assertEqual(
            "inconclusive_metadata_or_other_writers",
            qa.compare(before, copied, stage(n * 7, n * 3, 1), confirmed=True, bytes_written=n)[
                "attributed_synthetic_source_release"
            ],
        )
        with self.assertRaisesRegex(ValueError, "target volume identity changed"):
            qa.compare(before, copied, stage(n * 3, n * 3, 1, "replacement"), confirmed=True, bytes_written=n)


if __name__ == "__main__":
    unittest.main()
