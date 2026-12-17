import contextlib
import hashlib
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
                  CREATE TABLE agent_receipts(work_id, request_id, state, response, PRIMARY KEY(work_id, request_id));
                  INSERT INTO agent_jobs VALUES(2, 'running');
                  INSERT INTO agent_work VALUES(938472,2,'final',0,'private lease');
                  INSERT INTO agent_receipts VALUES(938472,'work_finish-51','bundle','private response');
                  INSERT INTO agent_receipts VALUES(938472,'work_apply_view-51','complete','private text');
                """)
                # IDs derived from the real composite dispatch JSON serialization.
                assessment = "finish:" + hashlib.sha256(b'[938472,"work_finish-51","assessment"]').hexdigest()
                annotation = "finish:" + hashlib.sha256(b'[938472,"work_finish-51","annotation"]').hexdigest()
                conn.executemany("INSERT INTO agent_receipts VALUES(938472,?,?,?)",
                                 [(assessment, "complete", "private text"),
                                  (annotation, "unknown private state", "private text")])
                conn.commit()
            observed = finish_state(db, 938472, 51)
            self.assertEqual(observed, dict(readback="ok", stage="final", busy=False,
                           has_lease=True, job_state="running",
                           receipts=dict(finish="bundle", assessment="complete", annotation="other")))
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                failure_receipt(root, 0, {"finish_phase": "identical_replay",
                                "finish_work_id": 938472, "cycle": 51}, RuntimeError("private failure"))
            rendered = buf.getvalue()
            self.assertNotIn("938472", rendered)
            self.assertNotIn("private", rendered)
            self.assertEqual(json.loads(rendered)["finish_state"], observed)
            self.assertEqual(json.loads(rendered)["finish_phase"], "identical_replay")
            self.assertEqual(finish_state(db, 938472, 52)["receipts"],
                             dict(finish="missing", assessment="missing", annotation="missing"))
            self.assertEqual(finish_state(db, 3, 51), {"readback": "missing_work"})

    def test_missing_db_not_created(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "absent.sqlite3"
            self.assertEqual(finish_state(db, 1, 1)["readback"], "sqlite_error")
            self.assertFalse(db.exists())

if __name__ == "__main__":
    unittest.main()
