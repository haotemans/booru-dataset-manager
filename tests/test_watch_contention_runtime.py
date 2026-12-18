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

    def test_mcp_page_distinguishes_sqlite_contention_from_schema_errors(self):
        with tempfile.TemporaryDirectory(prefix="bdm-page-") as tmp:
            root = Path(tmp).resolve()
            db = root / "catalog.sqlite3"
            library = root / "library"
            library.mkdir()
            binary = Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True)
            common = ["--catalog", db, "--library-root", library, "--project-root", root]
            subprocess.run([binary, "init", *common, "--allow-writes"], check=True,
                           capture_output=True, timeout=30)
            with subprocess.Popen([binary, "mcp-serve", *common],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
                lines = queue.Queue()

                def read():
                    for line in process.stdout:
                        lines.put(line)
                    lines.put(None)

                reader = threading.Thread(target=read, daemon=True)
                reader.start()

                def send(request):
                    process.stdin.write(json.dumps(dict(request, jsonrpc="2.0")).encode() + b"\n")
                    process.stdin.flush()

                def page(request_id):
                    send(dict(id=request_id, method="tools/call",
                              params=dict(name="bdm_changes", arguments=dict(after=0))))
                    reply = json.loads(lines.get(timeout=15))
                    self.assertEqual(reply["id"], request_id)
                    return json.loads(reply["result"]["content"][0]["text"])

                try:
                    send(dict(id=1, method="initialize", params=dict(protocolVersion="2024-11-05",
                              capabilities={}, clientInfo=dict(name="change-page-test", version="1"))))
                    self.assertEqual(json.loads(lines.get(timeout=15))["id"], 1)
                    send(dict(method="notifications/initialized"))
                    first = page(2)
                    self.assertEqual((first["events"], first["next_cursor"]), ([], 0))
                    with closing(sqlite3.connect(db)) as writer:
                        writer.execute("BEGIN EXCLUSIVE")
                        transient = page(3)
                        writer.rollback()
                        self.assertEqual(transient["error_kind"], "database_busy", transient)
                        self.assertEqual(page(4), first)
                        version = writer.execute("PRAGMA user_version").fetchone()[0]
                        writer.execute("PRAGMA user_version = 2147483647")
                        future = page(5)
                        self.assertEqual(future["error_kind"], "incompatible_schema", future)
                        self.assertEqual(writer.execute("PRAGMA user_version").fetchone()[0], 2147483647)
                        writer.execute(f"PRAGMA user_version = {version}")
                        writer.execute("UPDATE schema_migrations SET checksum='invalid' WHERE version=1")
                        writer.commit()
                        self.assertEqual(page(6)["error_kind"], "incompatible_schema")
                finally:
                    if process.poll() is None:
                        process.kill()
                    process.wait(timeout=10)
                    reader.join(timeout=5)
