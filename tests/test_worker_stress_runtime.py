"""Opt-in offline stress: real CLI, daemon and ten independent stdio MCP workers.

BDM_TEST_BIN=/absolute/path/to/bdm BDM_WORKER_STRESS_SIZE=1000 \
    python3 tests/test_worker_stress_runtime.py
BDM_TEST_BIN alone runs the 20-item CI cohort (includes 30s real TTL).
No model is invoked: captions are transport fixtures, not visual assessments.
"""
import base64
import concurrent.futures
import contextlib
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import tempfile
import threading
import time
import unittest
import zlib


WORKERS = 10
CAPTION = "A square of solid color."


def square(n):
    # Tiny variant of test_trial_runtime.fixture to bound concurrent decode costs.
    def chunk(kind, payload):
        body = kind + payload
        return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body))
    edge = 768 if n == 0 else 64  # Curation handoff requires a non-upscaled bucket.
    rows = (b"\x00" + bytes([n % 256, n // 256, 45]) * edge) * edge
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", edge, edge, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class Worker:
    def __init__(self, process):
        self.process = process
        self.seq = 0
        self.rpc("initialize", dict(protocolVersion="2024-11-05", capabilities={},
                                    clientInfo=dict(name="bdm-stress", version="1")))
        self.send(dict(jsonrpc="2.0", method="notifications/initialized"))

    def send(self, obj):
        self.process.stdin.write(json.dumps(obj).encode() + b"\n")
        self.process.stdin.flush()

    def rpc(self, method, params):
        self.seq += 1
        self.send(dict(jsonrpc="2.0", id=self.seq, method=method, params=params))
        line = self.process.stdout.readline()
        require(line, f"{method}: disconnected")
        reply = json.loads(line)
        require(reply.get("id") == self.seq and "result" in reply, f"{method}: invalid reply")
        return reply["result"]

    def call(self, operation, args, error=None):
        result = self.rpc("tools/call", dict(name="bdm_" + operation, arguments=args))
        parts = result["content"]
        meta = json.loads(parts[0]["text"])
        code = meta.get("code") if result.get("isError") else None
        require(bool(result.get("isError")) == (error is not None) and code == error,
                f"{operation}: expected {error}, got {code}")
        if operation == "work_view" and error is None:
            pixels = base64.b64decode(parts[1]["data"], validate=True)
            require(hashlib.sha256(pixels).hexdigest() == meta["display_preview"]["sha256"],
                    "preview bytes do not match digest")
        return meta


def envelope(item):
    return {k: item[k] for k in ("work_id", "lease_token", "generation")}


def write_request(item):
    return dict(**envelope(item), expected_sha256=item["expected_sha256"],
                request_id=f"save-{item['work_id']}-{item['generation']}",
                payload=dict(caption=CAPTION, reason="Synthetic transport fixture only",
                             model="synthetic-bdm-stress"))


@unittest.skipUnless(os.getenv("BDM_TEST_BIN"), "set BDM_TEST_BIN to a trusted BDM executable")
class Stress(unittest.TestCase):
    def test_worker_restart_and_replay(self):
        exe = Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True)
        count = int(os.getenv("BDM_WORKER_STRESS_SIZE", "20"))
        self.assertIn(count, (20, 100, 1000))
        with tempfile.TemporaryDirectory(prefix="bdm-stress-") as temp:
            root = Path(temp).resolve()
            db = root / "catalog.sqlite3"
            library = root / "library"
            library.mkdir()
            env = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "SYSTEMROOT"}}
            env.update({k: str(root) for k in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")})
            common = ["--catalog", db, "--project-root", root, "--library-root", library, "--allow-writes"]

            def cli(op, data=None):
                proc = subprocess.run([exe, op, *common, "--input", "-"], cwd=root, env=env,
                                      input=json.dumps(data or {}).encode(), capture_output=True, timeout=120)
                require(not proc.returncode, f"{op} failed: {proc.stdout[:180]!r} {proc.stderr[:180]!r}")
                return json.loads(proc.stdout)

            @contextlib.contextmanager
            def child(op, timeout=300):
                with subprocess.Popen([exe, op, *common], cwd=root, env=env, stdin=subprocess.PIPE,
                                      stdout=subprocess.PIPE if op == "mcp-serve" else subprocess.DEVNULL) as proc:
                    guard = threading.Timer(timeout, proc.kill)
                    guard.start()
                    try:
                        yield proc
                    finally:
                        guard.cancel()
                        if proc.poll() is None:
                            proc.kill()
                        proc.wait(timeout=10)

            def read(sql, params=()):
                with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                    return conn.execute(sql, params).fetchall()

            start = time.monotonic()
            self.assertTrue(cli("init")["initialized"])
            sources = {}
            ids = []
            for i in range(count):
                path = root / f"image-{i}.png"
                data = square(i)
                path.write_bytes(data)
                sources[path] = hashlib.sha256(data).hexdigest()
            paths = list(map(str, sources))
            for i in range(0, count, 64):
                batch = paths[i:i + 64]
                imported = cli("import_local", dict(paths=batch, collection="stress", minimum_short_side=1,
                                                   reason="Synthetic offline trial", model="synthetic"))
                self.assertEqual(imported["imported_count"], len(batch))
                ids.extend(item["id"] for item in imported["items"])
            self.assertEqual(len(set(ids)), count)
            # CLI takes a running MCP lease away, returns control and cancels the
            # subsequent lease. Neither old worker may read another preview.
            handoff = cli("job_submit", dict(request_id="handoff", media_ids=ids[:1],
                                             mode="curate", outputs=["caption"]))["job_id"]
            cli("jobs_tick")
            with child("mcp-serve") as proc:
                peer = Worker(proc)
                scope = dict(owner="handoff-check", job_id=handoff)
                first, = peer.call("work_claim", scope)["items"]
                cli("job_control", dict(job_id=handoff, action="handoff_human"))
                status = peer.call("job", dict(operation="job_status", input=dict(job_id=handoff)))
                self.assertEqual(status["handoff"], "human")
                peer.call("work_view", envelope(first), error="lease_lost")
                self.assertFalse(peer.call("work_claim", scope)["items"])
                cli("job_control", dict(job_id=handoff, action="handoff_agent"))
                second, = peer.call("work_claim", scope)["items"]
                self.assertGreater(second["generation"], first["generation"])
                cli("job_control", dict(job_id=handoff, action="cancel"))
                peer.call("work_view", envelope(second), error="lease_lost")
                self.assertEqual(cli("job_status", dict(job_id=handoff))["state"], "cancelled")

            submit = dict(request_id="stress-job", media_ids=ids, mode="annotate", outputs=["caption"])
            job = cli("job_submit", submit)["job_id"]
            self.assertEqual(cli("job_submit", submit)["job_id"], job)
            print(f"imported {count} unique images; job {job}", flush=True)

            with child("daemon-serve") as daemon:
                while read("SELECT count(*) FROM agent_work WHERE stage='annotation' AND job_id=?", (job,)) != [(count,)]:
                    self.assertIsNone(daemon.poll(), "daemon exited during preflight")
                    time.sleep(0.2)
                with child("mcp-serve") as proc:
                    former = Worker(proc)
                    orphan = former.call("work_claim", dict(owner="interrupted", job_id=job, limit=1,
                                                           ttl_seconds=30, request_id="interrupt"))["items"][0]
                    proc.kill()
                    proc.wait(timeout=10)
                daemon.kill()
                daemon.wait(timeout=10)
            print("killed one worker after claim and stopped daemon abruptly", flush=True)
            with child("daemon-serve") as daemon:
                while (cli("status")["daemon"] or {}).get("pid") != daemon.pid:
                    self.assertIsNone(daemon.poll(), "daemon restart failed")
                    time.sleep(0.1)
                self.assertTrue(cli("daemon_stop", dict(expected_pid=daemon.pid))["stop_requested"])
                self.assertEqual(daemon.wait(timeout=20), 0)

            barrier = threading.Barrier(WORKERS, timeout=60)

            def consume(index):
                done = []
                with child("mcp-serve", timeout=600) as proc:
                    agent = Worker(proc)
                    owner = f"worker-{index}"
                    barrier.wait()
                    while True:
                        request = dict(owner=owner, job_id=job, limit=1, request_id=f"{owner}-{len(done)}")
                        items = agent.call("work_claim", request)["items"]
                        if not done:
                            require(len(items) == 1, "worker starved on first claim")
                            barrier.wait()
                        if not items:
                            return done
                        item, = items
                        agent.call("work_view", envelope(item))
                        saved = agent.call("work_annotate", write_request(item))
                        require(saved["next_stage"] == "completed", "annotation not terminal")
                        done.append(item)

            with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS) as pool:
                groups = list(pool.map(consume, range(WORKERS)))
            completed = [item for group in groups for item in group]
            print("worker item counts:", [len(group) for group in groups], flush=True)
            with child("mcp-serve") as proc:
                recovered = Worker(proc)
                time.sleep(max(0, orphan["expires"] + 1 - time.time()))
                recovered.call("work_annotate", write_request(orphan), error="lease_lost")
                if len(completed) < count:
                    item, = recovered.call("work_claim", dict(owner="restarted", job_id=job,
                                                              request_id="resume"))["items"]
                    self.assertEqual(item["work_id"], orphan["work_id"])
                    recovered.call("work_view", envelope(item))
                    self.assertEqual(recovered.call("work_annotate", write_request(item))["next_stage"],
                                     "completed")
                    completed.append(item)
                self.assertCountEqual([item["media_id"] for item in completed], ids)
                self.assertEqual(len({item["work_id"] for item in completed}), count)
                replacement, = [item for item in completed if item["work_id"] == orphan["work_id"]]
                self.assertGreater(replacement["generation"], orphan["generation"])
                recovered.call("work_annotate", write_request(orphan), error="lease_lost")
                replay = None
                for _ in range(10):
                    result = recovered.call("work_annotate", write_request(completed[0]))
                    self.assertEqual(result["next_stage"], "completed")
                    if replay is not None:
                        self.assertEqual(result, replay)
                    replay = result
                self.assertFalse(recovered.call("work_claim", dict(owner="probe", job_id=job))["items"])

            self.assertEqual(cli("job_status", dict(job_id=job))["state"], "completed")
            # A human edits a managed TXT after the model view. Even explicit
            # overwrite permission at job submission cannot approve future text.
            conflict = cli("job_submit", dict(request_id="manual-edit", media_ids=ids[:1],
                                              mode="annotate", outputs=["caption"], overwrite=True))["job_id"]
            cli("jobs_tick")
            with child("mcp-serve") as proc:
                peer = Worker(proc)
                old, = peer.call("work_claim", dict(owner="late", job_id=conflict))["items"]
                peer.call("work_view", envelope(old))
                data, = read("SELECT metadata FROM media WHERE id=?", (ids[0],))
                managed = Path(json.loads(data[0])["path"]).resolve(strict=True)
                self.assertTrue(managed.is_relative_to(library.resolve()))
                sidecar = managed.with_suffix(".txt")
                self.assertFalse(sidecar.is_symlink())
                self.assertTrue(sidecar.is_file())
                sidecar.write_bytes(b"New manual edit.")
                peer.call("work_annotate", write_request(old), error="annotation_conflict")
                self.assertEqual(sidecar.read_bytes(), b"New manual edit.")

            self.assertEqual(read("PRAGMA quick_check"), [("ok",)])
            self.assertEqual(read("PRAGMA foreign_key_check"), [])
            self.assertEqual(read("SELECT count(*) FROM agent_work WHERE lease IS NOT NULL OR busy"), [(0,)])
            self.assertEqual(read("SELECT count(*) FROM audit_log WHERE action='agent_annotation'"), [(count,)])
            self.assertEqual(read("""SELECT count(DISTINCT w.media_id), count(*) FROM agent_work w
                                  JOIN media m ON m.id=w.media_id JOIN text_artifacts t ON t.media_id=m.id
                                  WHERE w.stage='completed' AND w.sha=json_extract(m.metadata,'$.sha256')
                                  AND t.kind='caption' AND t.is_current=1 AND t.state='complete'
                                  AND t.content=? AND w.job_id=?""", (CAPTION, job)), [(count, count)])
            records = read("SELECT metadata FROM media")
            self.assertEqual(len(records), count)
            for raw, in records:
                media = json.loads(raw)
                path = Path(media["path"]).resolve(strict=True)
                self.assertTrue(path.is_relative_to(library.resolve()))
                self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), media["sha256"])
            for path, expected in sources.items():
                self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), expected)
            print(json.dumps(dict(synthetic=True, workers=WORKERS, completed=count, expired_rejected=True,
                                  replays=10, effective_writes=count, handoff_cancel=True, manual_protected=True,
                                  elapsed_s=round(time.monotonic() - start, 3))))


if __name__ == "__main__":
    unittest.main()
