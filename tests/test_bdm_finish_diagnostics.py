import contextlib
import io
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

from scripts.bdm_mixed_soak import failure_receipt, finish_state


class FinishDiagnostics(unittest.TestCase):
    def test_snapshot_is_allowlisted_and_never_reveals_raw_evidence(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            db = root / "db.sqlite3"
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.executescript("""
                  CREATE TABLE agent_jobs(id, state);
                  CREATE TABLE agent_work(id, job_id, stage, busy, lease);
                  CREATE TABLE agent_receipts(work_id, state, response);
                  INSERT INTO agent_jobs VALUES(2, 'running');
                  INSERT INTO agent_work VALUES(938472,2,'final',0,'private lease');
                  INSERT INTO agent_receipts VALUES(938472,'bundle','private response');
                  INSERT INTO agent_receipts VALUES(938472,'unknown private state','private text');
                """)
            observed = finish_state(db, 938472)
            self.assertEqual(observed, dict(readback="ok", stage="final", busy=False,
                           has_lease=True, job_state="running", bundle_receipts=1,
                           complete_receipts=0))
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                failure_receipt(root, 0, {"finish_phase": "identical_replay",
                                "finish_work_id": 938472}, RuntimeError("private failure"))
            rendered = buf.getvalue()
            self.assertNotIn("938472", rendered)
            self.assertNotIn("private", rendered)
            self.assertEqual(json.loads(rendered)["finish_state"], observed)
            self.assertEqual(json.loads(rendered)["finish_phase"], "identical_replay")
            self.assertEqual(finish_state(db, 3), {"readback": "missing_work"})

    def test_missing_db_not_created(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "absent.sqlite3"
            self.assertEqual(finish_state(db, 1)["readback"], "sqlite_error")
            self.assertFalse(db.exists())

if __name__ == "__main__":
    unittest.main()
