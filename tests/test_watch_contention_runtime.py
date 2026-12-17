"""Real read-only CLI subscription vs an exclusive lock on a throwaway SQLite catalog."""
from contextlib import closing
import json
import os
from pathlib import Path
import queue
import sqlite3
import subprocess
import tempfile
import threading
import unittest


@unittest.skipUnless(os.getenv("BDM_TEST_BIN"), "set BDM_TEST_BIN to a trusted compiled CLI")
class WatchContention(unittest.TestCase):
    def test_transient_writer_keeps_subscription_and_cursor(self):
        with tempfile.TemporaryDirectory(prefix="bdm-watch-") as tmp:
            root = Path(tmp).resolve()
            db = root / "catalog.sqlite3"
            library = root / "library"
            library.mkdir()
            binary = Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True)

            def command(op):
                return [binary, op, "--catalog", db, "--library-root", library, "--project-root", root]

            subprocess.run([*command("init"), "--allow-writes"], check=True, capture_output=True, timeout=30)
            watch = subprocess.Popen([*command("watch"), "--input", "-"],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE)
            frames = queue.Queue()

            def read():
                for line in watch.stdout:
                    frames.put(line)
                frames.put(None)

            reader = threading.Thread(target=read, daemon=True)
            reader.start()
            try:
                watch.stdin.write(b'{"after":0,"limit":1}\n')
                watch.stdin.close()
                first = json.loads(frames.get(timeout=15))
                self.assertEqual((first["events"], first["next_cursor"]), ([], 0))
                with closing(sqlite3.connect(db)) as writer:
                    writer.execute("BEGIN EXCLUSIVE")
                    # Keep the lock past the 500 ms poll + 100 ms SQLite busy
                    # handler. No extra time is given to any business operation.
                    with self.assertRaises(queue.Empty):
                        unexpected = frames.get(timeout=1.2)
                        self.fail(f"subscription terminated or emitted a page while locked: {unexpected!r}")
                    writer.rollback()
                payload = {"request_id":"contention-test", "source":"safebooru", "query":"synthetic_only"}
                subprocess.run([*command("download_query_submit"), "--allow-writes", "--input", "-"],
                               input=json.dumps(payload).encode(), check=True, capture_output=True, timeout=30)
                # Only queue a download; never start the daemon or contact a provider.
                page = json.loads(frames.get(timeout=15))
                self.assertEqual((page["events"][0]["id"], page["next_cursor"]), (1, 1), page)
                self.assertEqual(page["events"][0]["topic"], "collection")
            finally:
                if watch.poll() is None:
                    watch.kill()
                watch.wait(timeout=10)
                reader.join(timeout=5)
                watch.stdout.close()
