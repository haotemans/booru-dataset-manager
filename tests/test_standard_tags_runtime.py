"""Real offline CLI against synthetic public metadata. Never contact Danbooru."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import unittest

from test_worker_stress_runtime import Worker, square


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


    def test_agent_cli_and_mcp_use_only_published_exact_evidence_without_saving(self):
        binary = Path(os.environ["BDM_TEST_BIN"]).resolve()
        with tempfile.TemporaryDirectory(prefix="bdm-standard-agent-") as td:
            root = Path(td).resolve()
            catalog = root / "catalog.sqlite3"
            library = root / "library"
            library.mkdir()
            path = root / "danbooru-standard-v1.sqlite3"
            env = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "SYSTEMROOT"}}
            env.update({key: str(root) for key in
                        ("HOME", "USERPROFILE", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR")})
            env.update(HTTPS_PROXY="http://127.0.0.1:1", HTTP_PROXY="http://127.0.0.1:1")
            flags = ["--catalog", catalog, "--project-root", root, "--library-root", library]

            def cli(operation, data=None, extra=(), check=True):
                result = subprocess.run([binary, operation, *flags, *extra, "--input", "-"],
                                        input=json.dumps(data or {}), cwd=root, env=env,
                                        text=True, capture_output=True, timeout=30)
                if check:
                    self.assertEqual(result.returncode, 0, str(result))
                    return json.loads(result.stdout)
                return result

            cli("init", extra=("--allow-writes",))
            fixture = root / "fixture.png"
            fixture.write_bytes(square(0))
            item, = cli("import_local", dict(paths=[str(fixture)], collection="fixture",
                        minimum_short_side=1, reason="offline synthetic", model="test"),
                        extra=("--allow-writes",))["items"]
            with closing(sqlite3.connect(catalog)) as db, db:
                db.execute("CREATE TABLE bdm_private_visual_tag_v1(tag TEXT PRIMARY KEY)")
                db.execute("INSERT INTO bdm_private_visual_tag_v1 VALUES('private_lighting')")
                db.execute("UPDATE tag_rules SET metadata=? WHERE id=1", (json.dumps({
                    "protected": ["not_for_agent", "protected_alias"],
                    "aliases": {"protected_alias": "protected_target"},
                    "categories": {"not_for_agent": 0},
                }),))
            keys = ["Public Lighting", "alias_term", "retired_term", "deprecated_term",
                    "category_one", "staged_only", "missing_term", "private lighting",
                    "not_for_agent", "protected_target", "masterpiece", "artist: test"]
            data = dict(media_id=item["id"], tags=keys)
            before_catalog = catalog.read_bytes()
            before_files = {p: p.read_bytes() for p in library.rglob("*") if p.is_file()}
            absent = cli("validate_visual_tags", data, extra=("--allow-writes",))
            self.assertEqual(absent["dictionary"], "absent")
            self.assertEqual(absent["terms"][0]["status"], "dictionary_unavailable")
            self.assertEqual(absent["terms"][7], {"index": 7, "status": "gallery_verified"})
            self.assertFalse(path.exists())

            with closing(sqlite3.connect(path)) as db, db:
                db.executescript(SCHEMA.read_text())
                when = "2026-01-01T00:00:00Z"
                rows = [(1, 0, 42, "public_lighting", None, 0, 32, None, 0, when),
                        (1, 0, 43, "retired_term", None, 0, 50, None, 0, when),
                        (1, 0, 44, "deprecated_term", None, 0, 22, None, 1, when),
                        (1, 0, 45, "category_one", None, 1, 33, None, 0, when),
                        (1, 0, 46, "protected_target", None, 0, 22, None, 0, when),
                        (1, 1, 23, "alias_term", "public_lighting", None, None, "active", None, when),
                        (1, 1, 24, "retired_term", "public_lighting", None, None, "retired", None, when),
                        (0, 0, 42, "staged_only", None, 0, 77, None, 0, when)]
                db.executemany("INSERT INTO entries VALUES(?,?,?,?,?,?,?,?,?,?)", rows)
            self.assertEqual(cli("validate_visual_tags", data)["dictionary"], "unpublished")
            with closing(sqlite3.connect(path)) as db, db:
                db.execute("UPDATE sync SET active=1,watermark=1700000000")
            before_dictionary = path.read_bytes()
            verified = cli("validate_visual_tags", data)
            self.assertEqual(verified["dictionary"], "published")
            self.assertEqual(verified["watermark_utc"], 1700000000)
            self.assertTrue(verified["read_only"])
            self.assertTrue(verified["annotation_write_policy_unchanged"])
            self.assertEqual(verified["terms"][0], {"index": 0, "status": "exact_standard_general",
                            "canonical_name": "public_lighting", "tag_id": 42})
            self.assertEqual([row["status"] for row in verified["terms"][1:]],
                             ["uncertain_alias", "uncertain_alias", "deprecated_standard_tag",
                              "not_standard_general", "missing_from_published", "missing_from_published",
                              "gallery_verified", "protected_tag", "uncertain_local_rule",
                              "non_visual_metadata", "invalid_syntax"])
            self.assertEqual([row for row in verified["terms"] if "canonical_name" in row],
                             [verified["terms"][0]])
            self.assertNotEqual(cli("validate_visual_tags", dict(data, tags=["x"] * 65),
                                    check=False).returncode, 0)
            self.assertNotEqual(cli("validate_visual_tags", dict(data, tags=["红" * 86]),
                                    check=False).returncode, 0)

            for allow_writes in (False, True):
                args = [binary, "mcp-serve", *flags] + (["--allow-writes"] if allow_writes else [])
                with subprocess.Popen(args, cwd=root, env=env, stdin=subprocess.PIPE,
                                      stdout=subprocess.PIPE) as proc:
                    guard = threading.Timer(20, proc.kill)
                    guard.start()
                    try:
                        client = Worker(proc)
                        request = dict(operation="validate_visual_tags", input=data)
                        result = client.rpc("tools/call", dict(name="bdm_agent", arguments=request))
                        self.assertFalse(result.get("isError", False))
                        self.assertEqual(len(result["content"]), 1, "no image content")
                        self.assertEqual(json.loads(result["content"][0]["text"]), verified)
                        if not allow_writes:
                            self.assertEqual(catalog.read_bytes(), before_catalog)
                            self.assertEqual(path.read_bytes(), before_dictionary)
                            self.assertEqual({p: p.read_bytes() for p in library.rglob("*")
                                              if p.is_file()}, before_files)
                        else:
                            client.call("view_image", dict(media_id=item["id"]))
                            attempted = client.call("save_annotation", dict(
                                media_id=item["id"], expected_sha256=item["sha256"],
                                tags=["public lighting"], reason="offline synthetic", model="test"))
                            self.assertEqual(attempted["status"], "needs_correction")
                            self.assertEqual(attempted["saved"], [])
                            self.assertEqual(attempted["tag_rejections"][0]["code"], "unknown_category")
                            self.assertEqual({p: p.read_bytes() for p in library.rglob("*")
                                              if p.is_file()}, before_files)
                    finally:
                        guard.cancel()
                        if proc.poll() is None:
                            proc.kill()
                        proc.wait(timeout=5)
