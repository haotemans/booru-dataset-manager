"""A protected library cannot be rebased by the offline relocation script."""
from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


class HeldLibraryTests(unittest.TestCase):
    def test_pending_overwrite_stops_relocation_before_copy(self):
        with TemporaryDirectory() as root:
            src = Path(root) / 'source'
            src.mkdir()
            db = src / 'catalog.sqlite3'
            project = Path(__file__).resolve().parents[1]
            original = src / 'library' / 'image.png'
            original.parent.mkdir()
            original.write_bytes(b'fixture')
            metadata = json.dumps({'path': str(original), 'thumbnail': str(original),
                                   'sha256': sha256(original.read_bytes()).hexdigest()})
            with closing(sqlite3.connect(db)) as connection, connection:
                for migration in sorted((project / 'crates/infrastructure/src/migrations').glob('*.sql')):
                    connection.executescript(migration.read_text(encoding='utf-8'))
                connection.executescript("""
                    CREATE TABLE overwrite_journal(
                        media_id INTEGER PRIMARY KEY REFERENCES media(id),
                        previous TEXT NOT NULL, image BLOB, thumbnail BLOB NOT NULL);
                """)
                connection.execute("INSERT INTO media(md5,metadata) VALUES('fixture',?)", (metadata,))
                connection.execute("INSERT INTO overwrite_journal SELECT id,metadata,NULL,x'01' FROM media")
            before = db.read_bytes()
            dst = Path(root) / 'destination'
            script = project / 'scripts' / 'relocate_data.py'
            result = subprocess.run([sys.executable, str(script), str(src), str(dst)],
                                    text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('overwrite_journal', result.stderr)
            self.assertEqual(db.read_bytes(), before)
            self.assertFalse(dst.exists())
            self.assertFalse(dst.with_name(dst.name + '.relocation-staging').exists())
            with closing(sqlite3.connect(db)) as connection, connection:
                connection.execute("DELETE FROM overwrite_journal")
            result = subprocess.run([sys.executable, str(script), str(src), str(dst)],
                                    text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((dst / 'library' / 'image.png').read_bytes(), original.read_bytes())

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
