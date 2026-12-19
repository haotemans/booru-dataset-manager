"""Real offline CLI against synthetic public metadata. Never contact Danbooru."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCHEMA = ROOT / "crates/infrastructure/src/danbooru/standard/schema.sql"


@unittest.skipUnless(os.environ.get("BDM_TEST_BIN"), "set BDM_TEST_BIN to the candidate executable")
class StandardDictionaryCLI(unittest.TestCase):
    def test_lookup_requires_published_generation_and_no_implicit_install(self):
        binary = Path(os.environ["BDM_TEST_BIN"]).resolve()
        with tempfile.TemporaryDirectory() as td:
            def cmd(action, *args):
                return subprocess.run([binary, "standard-tags", action, "--root", td, *args],
                                      capture_output=True, text=True, timeout=10, check=False)
            path = Path(td) / "danbooru-standard-v1.sqlite3"
            self.assertNotEqual(cmd("status").returncode, 0)
            self.assertNotEqual(cmd("sync").returncode, 0)
            self.assertNotEqual(cmd("sync", "--allow-writes", "--pages", "33").returncode, 0)
            self.assertFalse(path.exists())
            with closing(sqlite3.connect(path)) as db, db:
                db.executescript(SCHEMA.read_text())
                db.execute("INSERT INTO entries VALUES(1,0,42,'visible_tag',NULL,4,32,NULL,0,'2026-01-01T00:00:00Z')")
                db.execute("INSERT INTO entries VALUES(1,1,22,'source_alias','visible_tag',NULL,NULL,'active',NULL,'2026-01-01T00:00:00Z')")
            self.assertNotEqual(cmd("lookup", "--name", "source_alias").returncode, 0)
            with closing(sqlite3.connect(path)) as db, db:
                db.execute("UPDATE sync SET active=1,watermark=1700000000")
                db.execute("INSERT INTO entries VALUES(0,0,42,'hidden_candidate',NULL,0,77,NULL,0,'2026-01-01T00:00:00Z')")
            result = cmd("lookup", "--name", "source_alias")
            self.assertEqual(result.returncode, 0, result.stderr)
            output = json.loads(result.stdout)
            self.assertEqual(output["record"]["tag_id"], 42)
            self.assertEqual(output["record"]["canonical_name"], "visible_tag")
            self.assertEqual(output["aliases"], ["source_alias"])
            self.assertIsNone(json.loads(cmd("lookup", "--name", "hidden_candidate").stdout)["record"])
