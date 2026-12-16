"""Opt-in synthetic, local-only, real bdm CLI + stdio MCP integration.
The observations below are test labels, never model outputs or visual QA.
"""
import base64
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import tempfile
import unittest
import zlib


def drawing(changed):
    def chunk(kind, body):
        return (struct.pack(">I", len(body)) + kind + body
                + struct.pack(">I", zlib.crc32(kind + body)))

    plain = b"\x00" + b"\xff\xff\xff" * 768
    blue = b"\x00" + b"\xff\xff\xff" * 160 + b"\x00\x00\xff" * 64 + b"\xff\xff\xff" * 544
    rows = plain * 240 + (blue if changed else plain) * 64 + plain * 464
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 768, 768, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


@unittest.skipUnless(os.getenv("BDM_TEST_BIN"), "set BDM_TEST_BIN to a trusted BDM agent binary")
class EditPair(unittest.TestCase):
    def test_cli_proof_then_stdio_review_and_publication(self):
        bdm = Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True)
        tmp = tempfile.TemporaryDirectory(prefix="bdm-edit-")
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name).resolve()
        library, store, previews = [root / p for p in ("library", "output", "inspect")]
        for folder in (library, store, previews):
            folder.mkdir()
        env = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "SYSTEMROOT"}}
        env.update({k: str(root) for k in ("HOME", "USERPROFILE", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR")})
        common = ["--catalog", root / "catalog.sqlite3", "--project-root", root, "--library-root", library]

        def call(op, data, *flags, code=0):
            res = subprocess.run([bdm, op, *common, "--input", "-", *flags], cwd=root, env=env,
                                 input=json.dumps(data).encode(), capture_output=True, timeout=30)
            self.assertEqual(res.returncode, code, (op, res.stdout[:400], res.stderr[:400]))
            return json.loads(res.stdout)

        def mcp(requests):
            # A fresh server for each phase; never rely on process-local "seen" for another tool.
            lines = [{"id": 1, "method": "initialize",
                      "params": {"protocolVersion": "2024-11-05", "capabilities": {},
                                 "clientInfo": {"name": "edit-fixture", "version": "1"}}},
                     {"method": "notifications/initialized"}]
            # Use a reader thread and bounded waits to preserve ordering of view/assess.
            import queue
            import threading
            with subprocess.Popen([bdm, "mcp-serve", *common, "--allow-writes"], cwd=root, env=env,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
                messages = queue.Queue(maxsize=4)

                def read():
                    for line in proc.stdout:
                        messages.put(json.loads(line), timeout=15)

                thread = threading.Thread(target=read, daemon=True)
                thread.start()
                results = []
                try:
                    lines.extend({"id": i, "method": "tools/call", "params": {"name": name, "arguments": args}}
                                 for i, (name, args) in enumerate(requests, 2))
                    for frame in lines:
                        proc.stdin.write((json.dumps(dict(frame, jsonrpc="2.0")) + "\n").encode())
                        proc.stdin.flush()
                        if "id" not in frame:
                            continue
                        msg = messages.get(timeout=30)
                        self.assertEqual(msg["id"], frame["id"])
                        self.assertNotIn("error", msg)
                        if frame["id"] == 1:
                            continue
                        result = msg["result"]
                        self.assertFalse(result.get("isError"), str(result)[:512])
                        if frame["params"]["name"] == "bdm_view_image":
                            self.assertTrue(base64.b64decode(result["content"][1]["data"]))
                        results.append(json.loads(result["content"][0]["text"]))
                finally:
                    proc.stdin.close()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                    thread.join(timeout=5)
                return results

        call("init", {}, "--allow-writes")
        paths = [root / "before.png", root / "after.png"]
        for idx, path in enumerate(paths):
            path.write_bytes(drawing(idx))
        rows = call("import_local", dict(paths=list(map(str, paths)), collection="edit_fixture",
                                         minimum_short_side=1, reason="synthetic", model="unknown"),
                    "--allow-writes")["items"]
        pair = dict(media_ids=[r["id"] for r in rows], expected_sha256=[r["sha256"] for r in rows], ratio="1:1")
        steps = []
        for r in rows:
            steps.append(("bdm_view_image", dict(media_id=r["id"])))
            steps.append(("bdm_assess", dict(media_id=r["id"], expected_sha256=r["sha256"],
                                             decision="keep", stage="final", style="synthetic",
                                             reason="synthetic test label", model="unknown", retained_elements=[])))
        mcp(steps)
        # Seed a single advisory relation in this temporary catalog. This
        # exercises the actual transport, not a claim of model discovery.
        first, second = sorted(pair["media_ids"])
        with sqlite3.connect(root / "catalog.sqlite3") as db:
            db.execute("INSERT INTO duplicate_candidates VALUES(?,?,?)",
                       (first, second, json.dumps(dict(first=first, second=second, state="pending"))))
        db.close()
        sampled = mcp([("bdm_edit_pair", dict(action="sample", media_ids=pair["media_ids"], limit=1))])[0]
        self.assertEqual(sampled["candidate_probes"], 1)
        self.assertTrue(sampled["catalog_hints_only"])
        self.assertEqual(len(sampled["proposals"]), 1)
        inspect = sampled["proposals"][0]["inspect"]
        self.assertEqual(inspect, dict(action="inspect", pair={k: pair[k] for k in ("media_ids", "expected_sha256")}))
        inspect["pair"]["ratio"] = "1:1"
        call("edit_pair", inspect, "--output", library / "refused.png", code=2)
        self.assertFalse((library / "refused.png").exists())
        sheet = previews / "pair.png"
        proof = call("edit_pair", inspect, "--output", sheet)
        self.assertEqual(proof["preview_sha256"], digest(sheet))
        self.assertFalse(proof["semantics_verified"])
        self.assertEqual(proof["plan"]["difference"]["bbox_pixels_xyxy"], [160, 240, 224, 304])
        review = dict(reviewer="local synthetic fixture", model="unknown", inspected_and_aligned=True,
                      edit_types=["object_add"], instruction_short="Add a blue block.",
                      instruction_long="Add a blue square to the left on the white background.",
                      preserve=["white background"], changed_regions=[dict(
                          bbox=proof["plan"]["difference"]["bbox"], description="A blue square appears.")])
        request = dict(action="export", pair=pair, store=str(store), review=review,
                       expected_plan_sha256=proof["plan_sha256"], expected_preview_sha256=proof["preview_sha256"])
        self.assertEqual(call("edit_pair", request, code=2)["code"], "read_only")
        self.assertFalse(list(store.iterdir()))
        result, = mcp([("bdm_edit_pair", request)])
        output = store / result["package"]
        manifest = output / "edit_pairs.jsonl"
        self.assertEqual(result["manifest_sha256"], digest(manifest))
        row = json.loads(manifest.read_bytes())
        for side in ("source", "target"):
            self.assertEqual(row[side + "_sha256"], digest(output / row[side]))
        self.assertIsNone(row["mask"])
        self.assertEqual(call("edit_pair", request, "--allow-writes", code=2)["code"], "idempotency_conflict")
        self.assertEqual(result["manifest_sha256"], digest(manifest))
        for idx, path in enumerate(paths):
            self.assertEqual(path.read_bytes(), drawing(idx))
