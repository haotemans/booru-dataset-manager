"""Receipt consistency only: these small fixtures are not timed soak evidence."""
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.bdm_verify_mixed_soak import verify


def receipt(counts):
    digest = "a" * 64
    rows = [dict(kind="configuration", workload="generated_png_and_scripted_judgment",
                 network=False, binary_sha256=digest, planned_seconds=3, export_every=2, interval=1),
            dict(kind="ready", daemon_pid=123)]
    for i, count in enumerate(counts, 1):
        row = dict(kind="sample", daemon_pid=123, elapsed_seconds=i, production_seconds=.1,
                   crops=i, generated_images=i + 1, exports=i // 2, exported_images=2 * (i // 2))
        if count is not None:
            row["event_pages"] = count
        rows.append(row)
    rows.append(dict(kind="summary", workload="synthetic_cli_ingest_crop_annotate_event_replay",
                     daemon_pid=123, daemon_exit=0, seconds=3, quick_check="ok",
                     integrity_check="ok", foreign_key_errors=0, outstanding_leases=0,
                     verified_jobs=3, crops=3, generated_images=4, exports=1, exported_images=2,
                     event_pages=counts[-1]))
    return verify(map(json.dumps, rows), 3, digest, 2, require_integrity=True)


class PageReceipts(unittest.TestCase):
    def test_multiple_pages_can_be_replayed_in_a_single_cycle(self):
        self.assertEqual(receipt([2, 5, 6])["event_pages"], 6)

    def test_no_eventless_cycle_can_be_hidden_by_a_later_replay(self):
        # The terminal replay count alone exceeds the number of completed jobs.
        for counts in ([0, 2, 3], [2, 2, 4], [2, 1, 4], [2, None, 4],
                       [True, 2, 4], [1, 2.5, 4]):
            with self.subTest(counts=counts), self.assertRaisesRegex(ValueError, "event pages"):
                receipt(counts)


if __name__ == "__main__":
    unittest.main()
