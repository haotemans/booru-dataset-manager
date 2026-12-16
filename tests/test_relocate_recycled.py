"""A protected library cannot be rebased by the offline relocation script."""
from contextlib import closing
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


class HeldLibraryTests(unittest.TestCase):
    def test_relocation_aborts_before_copying(self):
        with TemporaryDirectory() as root:
            src = Path(root) / 'source'
            src.mkdir()
            db = src / 'catalog.sqlite3'
            with closing(sqlite3.connect(db)) as connection:
                connection.executescript("""
                    CREATE TABLE agent_reviews(media_id INTEGER PRIMARY KEY, decision TEXT);
                    INSERT INTO agent_reviews VALUES(1,'recycled');
                """)
            before = db.read_bytes()
            dst = Path(root) / 'destination'
            script = Path(__file__).resolve().parents[1] / 'scripts' / 'relocate_data.py'
            result = subprocess.run([sys.executable, str(script), str(src), str(dst)],
                                    text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('restore recycled images', result.stderr)
            self.assertEqual(db.read_bytes(), before)
            self.assertFalse(dst.exists())
            self.assertFalse(dst.with_name(dst.name + '.relocation-staging').exists())
