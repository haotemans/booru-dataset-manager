import json
import os
from contextlib import closing
from pathlib import Path
import shutil
import sqlite3
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
import zlib

sys.path.insert(0, os.environ.get("BDM_TEST_SCRIPTS") or str(Path(__file__).resolve().parents[1] / "scripts"))
from modelscope_backup import BackupError, DATABASE, file_info
from portable_batch import (MANIFEST, V3_LOCAL_TABLES, export_batch, import_batch, imported_paths,
                            repository_backup, repository_import)


class FakeRepository:
    def __init__(self):
        self.objects = {}

    def upload(self, key, path):
        self.objects[key] = path.read_bytes()

    def fetch(self, key, target, expected=None, missing_ok=False):
        if key not in self.objects:
            if missing_ok:
                return False
            raise BackupError("not found")
        target.write_bytes(self.objects[key])
        if expected is not None and file_info(target) != expected:
            raise BackupError("remote checksum mismatch")
        return True


class PortableBatchTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.data = self.root / "source"
        library = self.data / "library"
        library.mkdir(parents=True)
        self.catalog = self.data / DATABASE
        self.bundle = self.root / "export"
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.executescript("""PRAGMA user_version=7;
                CREATE TABLE collections(id INTEGER PRIMARY KEY);
                CREATE TABLE media(id INTEGER PRIMARY KEY, metadata TEXT);
                CREATE TABLE ingest_jobs(id INTEGER PRIMARY KEY, collection_id INTEGER REFERENCES collections(id));
                CREATE TABLE collection_media(collection_id INTEGER REFERENCES collections(id), media_id INTEGER REFERENCES media(id));
                CREATE TABLE text_artifacts(media_id INTEGER REFERENCES media(id), content TEXT);
                CREATE TABLE workflow_jobs(id INTEGER PRIMARY KEY, metadata TEXT);
                CREATE TABLE agent_jobs(id INTEGER PRIMARY KEY REFERENCES workflow_jobs(id), state TEXT, plan TEXT);
                CREATE TABLE agent_work(id INTEGER PRIMARY KEY, job_id INTEGER REFERENCES agent_jobs(id), media_id INTEGER REFERENCES media(id), stage TEXT, busy INTEGER, lease TEXT, owner TEXT, expires INTEGER, generation INTEGER, viewed TEXT, preview TEXT);
                CREATE TABLE agent_handoffs(job_id INTEGER REFERENCES agent_jobs(id), human INTEGER);
                CREATE TABLE audit_log(action TEXT, metadata TEXT);
                CREATE TABLE agent_claims(request_id TEXT, response TEXT);
                INSERT INTO collections VALUES (5),(6);
                INSERT INTO workflow_jobs VALUES (9,'{"state":"running"}'),(10,'{"state":"running"}');
                INSERT INTO agent_jobs VALUES(9,'running','{"mode":"curate"}'),(10,'running','{"mode":"curate"}');
                INSERT INTO agent_handoffs VALUES (9,1),(10,0);
                INSERT INTO agent_claims VALUES('request_1','live-lease-secret');
                INSERT INTO audit_log VALUES('agent_annotation','{"id":1,"reason":"kept"}'),
                                            ('agent_annotation','{"id":3,"reason":"private other batch"}');
            """)
            for n in (1, 2, 3):
                folder = library / str(n)
                folder.mkdir()
                image = folder / "current.png"
                image.write_bytes(f"cropped pixels {n}".encode())
                sidecar = image.with_suffix(".txt")
                sidecar.write_text(f"caption {n}")
                original = folder / "downloaded-original.jpg"
                original.write_bytes(f"original pixels {n}".encode())
                meta = {
                    "path": str(image), "thumbnail": str(image),
                    "sha256": file_info(image)["sha256"],
                    "post": {"id": n, "file_ext": "jpg", "file_url": f"https://example.test/{n}.jpg"},
                    "edit": {"crop": [3, 4, 800, 800], "source_archive": {
                        "path": str(original), "sha256": file_info(original)["sha256"]}},
                }
                db.execute("INSERT INTO media VALUES(?,?)", (n, json.dumps(meta)))
                db.execute("INSERT INTO collection_media VALUES(?,?)", (5 if n < 3 else 6, n))
                db.execute("INSERT INTO text_artifacts VALUES(?,?)", (n, f"caption {n}"))
                db.execute("INSERT INTO agent_work VALUES(?,?,?,?,0,?,?,?,?,?,?)", (
                    n + 20, 9 if n < 3 else 10, n, "completed" if n == 1 else "final",
                    "lease-token-" + str(n), "my-pc", 4000, 3, "view-proof", "preview-proof",
                ))

    def test_v3_vision_receipts_are_accounted_before_portable_batch_pruning(self):
        with closing(sqlite3.connect(self.catalog)) as db, db:
            for sql in V3_LOCAL_TABLES.values():
                db.execute(sql)
            db.execute("INSERT INTO desktop_artifact_cursor VALUES(1,99)")
            db.execute("INSERT INTO desktop_repair_cursor VALUES(1,90)")
            db.execute("INSERT INTO desktop_edit_guard VALUES(1,'local-editor',123)")
            db.execute("INSERT INTO agent_vision_attempts VALUES("
                       "'proof',9,22,3,'final','test','caption','v1',10,0,0,0,'unconfirmed',NULL)")
        with self.assertRaisesRegex(BackupError, "unresolved visual dispatches"):
            export_batch(self.data, 9, self.bundle)
        self.assertFalse(self.bundle.exists())
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.execute("UPDATE agent_vision_attempts SET state='accepted'")
        export_batch(self.data, 9, self.bundle)
        with closing(sqlite3.connect(self.bundle / DATABASE)) as db:
            for table in V3_LOCAL_TABLES:
                self.assertEqual(db.execute(f"SELECT count(*) FROM {table}").fetchone(), (0,))
        with closing(sqlite3.connect(self.catalog)) as db:
            self.assertEqual(db.execute("SELECT state FROM agent_vision_attempts").fetchone(), ("accepted",))
            self.assertEqual(db.execute("SELECT event_id FROM desktop_artifact_cursor").fetchone(), (99,))
            self.assertEqual(db.execute("SELECT media_id FROM desktop_edit_guard").fetchone(), (1,))

    def test_only_unused_allowances_move_without_local_receipts(self):
        with closing(sqlite3.connect(self.catalog)) as db, db:
            for sql in V3_LOCAL_TABLES.values():
                db.execute(sql)
            db.execute("CREATE INDEX agent_receipt_due ON agent_provider_receipts(status,due)")
            db.execute("INSERT INTO agent_standby VALUES (9,3,'{}','standby','handoff',0,'',10)")
            db.execute("INSERT INTO agent_provider_receipts VALUES("
                       "'proof','local-only','binding','sha','rev','locks','saved',0,0,0,'work_annotate',3)")
            db.execute("INSERT INTO agent_vision_attempts VALUES("
                       "'unused',9,23,4,'annotation','test','caption','v1',10,0,0,0,'not_executed',NULL)")
            db.execute("INSERT INTO agent_handoff_wait VALUES (9, 0, 0)")
            db.execute("INSERT INTO agent_vision_limits VALUES (9,2,4,100),(10,3,7,900)")
            db.execute("INSERT INTO agent_vision_attempts VALUES("
                       "'proof',9,22,3,'final','test','caption','v1',10,0,0,0,'accepted',?)",
                       (json.dumps({"usage": {"cost_microusd": 35}}),))
            db.execute("INSERT INTO agent_vision_reservations VALUES ('proof',55)")
        with self.assertRaisesRegex(BackupError, "pending handoff"):
            export_batch(self.data, 9, self.bundle)
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.execute("DELETE FROM agent_handoff_wait")
        export_batch(self.data, 9, self.bundle)
        with closing(sqlite3.connect(self.bundle / DATABASE)) as db:
            self.assertEqual(db.execute("SELECT * FROM agent_vision_limits").fetchall(), [(9, 2, 3, 65)])
            self.assertEqual(db.execute("SELECT * FROM agent_vision_reservations").fetchall(), [])
            self.assertEqual(db.execute("SELECT * FROM agent_standby").fetchall(), [])
            self.assertEqual(db.execute("SELECT * FROM agent_provider_receipts").fetchall(), [])
        received = self.root / "received"
        import_batch(self.bundle, received)
        self.assert_restored(received)
        with closing(sqlite3.connect(received / DATABASE)) as db:
            self.assertEqual(db.execute("SELECT * FROM agent_vision_limits").fetchall(), [(9, 2, 3, 65)])
        with closing(sqlite3.connect(self.catalog)) as db:
            self.assertEqual(db.execute("SELECT calls,microusd FROM agent_vision_limits WHERE job_id=9").fetchone(),
                             (4, 100))

    def test_imitation_v3_table_does_not_gain_portable_trust(self):
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.execute("CREATE TABLE desktop_artifact_cursor (id INTEGER PRIMARY KEY, arbitrary TEXT)")
        with self.assertRaisesRegex(BackupError, "Unknown V3 local checkpoint"):
            export_batch(self.data, 9, self.bundle)
        self.assertFalse(self.bundle.exists())

    def test_overwrite_journal_requires_matching_schema_and_no_pending_media(self):
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.execute("""CREATE TABLE IF NOT EXISTS overwrite_journal(
                media_id INTEGER PRIMARY KEY REFERENCES media(id),
                previous TEXT NOT NULL, image BLOB, thumbnail BLOB NOT NULL)""")
            db.execute("INSERT INTO overwrite_journal SELECT id,metadata,NULL,x'01' FROM media WHERE id=3")
        # A pending overwrite outside the selected job is still a live file transaction.
        with self.assertRaisesRegex(BackupError, "overwrite_journal"):
            export_batch(self.data, 9, self.bundle)
        self.assertFalse(self.bundle.exists())
        with closing(sqlite3.connect(self.catalog)) as db, db:
            self.assertEqual(db.execute("SELECT media_id FROM overwrite_journal").fetchall(), [(3,)])
            db.execute("DELETE FROM overwrite_journal")
        export_batch(self.data, 9, self.bundle)
        received = self.root / "received"
        import_batch(self.bundle, received)
        self.assert_restored(received)
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.execute("DROP TABLE overwrite_journal")
            db.execute("CREATE TABLE overwrite_journal (media_id INTEGER PRIMARY KEY, arbitrary TEXT)")
        with self.assertRaisesRegex(BackupError, "Unknown"):
            export_batch(self.data, 9, self.root / "imitation")

    def assert_restored(self, received):
        with closing(sqlite3.connect(received / DATABASE)) as db, db:
            self.assertEqual(db.execute("SELECT id FROM media ORDER BY id").fetchall(), [(1,), (2,)])
            self.assertEqual(db.execute("SELECT id,state FROM agent_jobs").fetchall(), [(9, "paused")])
            self.assertEqual(db.execute("SELECT human FROM agent_handoffs").fetchall(), [(1,)])
            self.assertEqual(db.execute(
                "SELECT id,stage,owner,lease,generation FROM agent_work ORDER BY id"
            ).fetchall(), [(21, "completed", None, None, 4), (22, "final", None, None, 4)])
            self.assertEqual(db.execute("SELECT COUNT(*) FROM audit_log").fetchone(), (1,))
            self.assertEqual(db.execute("SELECT COUNT(*) FROM agent_claims").fetchone(), (0,))
            self.assertEqual(db.execute("SELECT content FROM text_artifacts ORDER BY media_id").fetchall(),
                             [("caption 1",), ("caption 2",)])
            item = json.loads(db.execute("SELECT metadata FROM media WHERE id=1").fetchone()[0])
        image = Path(item["path"])
        self.assertEqual(image.read_bytes(), b"cropped pixels 1")
        self.assertEqual(image.with_suffix(".txt").read_text(), "caption 1")
        self.assertEqual(Path(item["edit"]["source_archive"]["path"]).read_bytes(), b"original pixels 1")
        self.assertEqual(item["post"]["file_url"], "https://example.test/1.jpg")
        self.assertEqual(item["edit"]["crop"], [3, 4, 800, 800])
        self.assertFalse((received / "library" / "3").exists())

    def test_unknown_trigger_and_imitation_feed_fail_closed(self):
        for sql in [
            "CREATE TRIGGER extra AFTER UPDATE ON media BEGIN SELECT 1; END",
            "CREATE TRIGGER bdm_catalog_evt_media_update AFTER UPDATE ON media BEGIN SELECT 1; END",
            "CREATE TABLE bdm_catalog_evt_v1(id INTEGER PRIMARY KEY)",
            "CREATE TABLE agent_refresh_subscriptions(id INTEGER PRIMARY KEY)",
        ]:
            with self.subTest(sql=sql), closing(sqlite3.connect(self.catalog)) as db:
                db.execute(sql)
                with self.assertRaises(BackupError):
                    export_batch(self.data, 9, self.bundle)
                self.assertFalse(self.bundle.exists())
                kind, name = sql.split()[1:3]
                db.execute(f"DROP {kind} {name.split('(')[0]}")

    def install_fixture_holds(self, db):
        db.executescript("""
            ALTER TABLE media ADD COLUMN md5 TEXT;
            CREATE TABLE agent_reviews(media_id INTEGER PRIMARY KEY REFERENCES media(id), decision TEXT, report TEXT);
            CREATE TABLE deletion_journal(media_id INTEGER PRIMARY KEY REFERENCES media(id), metadata TEXT);
            INSERT INTO agent_reviews VALUES
                (1,'recycled','{"recycle":{"batch_id":"selected-fixture"}}'),
                (3,'recycled','{"recycle":{"batch_id":"private unselected hold"}}');
        """)
        ddl = (Path(__file__).resolve().parents[1] /
               "crates/infrastructure/src/agent/recycle/guard.sql").read_text(encoding="utf-8")
        db.executescript(ddl)

    def test_selected_recycle_remains_guarded_after_offline_transfer(self):
        with closing(sqlite3.connect(self.catalog)) as db:
            self.install_fixture_holds(db)
        export_batch(self.data, 9, self.bundle)
        received = self.root / "received"
        import_batch(self.bundle / MANIFEST, received)
        for catalog, expected_ids in [(self.catalog, [1, 3]), (received / DATABASE, [1])]:
            with closing(sqlite3.connect(catalog)) as db:
                self.assertEqual(db.execute(
                    "SELECT media_id FROM agent_reviews WHERE decision='recycled' ORDER BY media_id"
                ).fetchall(), [(ident,) for ident in expected_ids])
                self.assertEqual(db.execute("SELECT report FROM agent_reviews WHERE media_id=1").fetchone(),
                                 ('{"recycle":{"batch_id":"selected-fixture"}}',))
                with self.assertRaisesRegex(sqlite3.IntegrityError, "restore_recycled_media_first"):
                    db.execute("INSERT INTO deletion_journal VALUES(1,'legacy intent')")
                with self.assertRaisesRegex(sqlite3.IntegrityError, "restore_recycled_media_first"):
                    db.execute("UPDATE agent_reviews SET decision='defer' WHERE media_id=1")
        self.assertNotIn(b"private unselected hold", (self.bundle / DATABASE).read_bytes())

    def test_unguarded_or_imitation_recycle_objects_fail_closed(self):
        with closing(sqlite3.connect(self.catalog)) as db:
            self.install_fixture_holds(db)
            db.executescript("""
                DROP TRIGGER bdm_recycle_guard_review_update;
                CREATE TRIGGER bdm_recycle_guard_review_update BEFORE UPDATE ON agent_reviews
                BEGIN SELECT 1; END;
            """)
            with self.assertRaisesRegex(BackupError, "recycle guard schema"):
                export_batch(self.data, 9, self.bundle)
            objects = db.execute("SELECT type,name FROM sqlite_schema WHERE name GLOB 'bdm_recycle_guard_*'").fetchall()
            for kind, name in objects:
                db.execute(f'DROP {kind} "{name}"')
            with self.assertRaisesRegex(BackupError, "Active recycle holds require"):
                export_batch(self.data, 9, self.bundle)
        self.assertFalse(self.bundle.exists())

    def test_export_removes_host_bound_schedules_from_staged_copy_only(self):
        schema = Path(__file__).resolve().parents[1] / "crates/infrastructure/src/agent/downloads/schema.sql"
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.executescript(schema.read_text(encoding="utf-8"))
            db.execute("INSERT INTO ingest_jobs VALUES(4,5)")
            db.execute("INSERT INTO agent_downloads VALUES(4,'initial','fingerprint','completed',0)")
            db.execute("""INSERT INTO agent_refresh_subscriptions
                VALUES(1,'scope',4,4,5,'safebooru',?,1800,0,'active',NULL)""",
                ("d" * 64,))
        export_batch(self.data, 9, self.bundle)
        received = self.root / "scheduled-restore"
        import_batch(self.bundle / MANIFEST, received)
        for path, n in [(self.catalog, 1), (self.bundle / DATABASE, 0), (received / DATABASE, 0)]:
            with closing(sqlite3.connect(path)) as db:
                self.assertEqual(db.execute("SELECT count(*) FROM agent_refresh_subscriptions").fetchone(), (n,))

    def test_offline_export_then_import_from_json(self):
        export_batch(self.data, 9, self.bundle)
        self.assertNotIn(b"live-lease-secret", (self.bundle / DATABASE).read_bytes())
        self.assertNotIn(b"private other batch", (self.bundle / DATABASE).read_bytes())
        with closing(sqlite3.connect(self.catalog)) as db, db:
            self.assertEqual(db.execute("SELECT lease FROM agent_work WHERE id=21").fetchone()[0],
                             "lease-token-1")
        shutil.rmtree(self.data)
        received = self.root / "new-machine"
        import_batch(self.bundle / MANIFEST, received)
        self.assert_restored(received)

    def test_repository_backup_and_json_restore(self):
        export_batch(self.data, 9, self.bundle)
        repository = FakeRepository()
        manifest = repository_backup(self.bundle, repository)
        self.assertTrue(list(repository.objects)[-1].endswith("batch.json"))
        selection = self.root / MANIFEST
        shutil.copyfile(self.bundle / MANIFEST, selection)
        shutil.rmtree(self.data)
        shutil.rmtree(self.bundle)
        received = self.root / "new-machine"
        repository_import(repository, manifest["id"], received, selection)
        self.assert_restored(received)

    def test_unsafe_manifest_stops_before_any_payload_transfer(self):
        manifest = export_batch(self.data, 9, self.bundle)
        repository = FakeRepository()
        key = f"portable-batches/{manifest['id']}/{MANIFEST}"
        manifest["files"]["library/COM¹ .txt"] = manifest["files"].pop("library/1/current.txt")
        repository.objects[key] = json.dumps(manifest).encode()
        destination = self.root / "received"
        with patch.object(repository, "fetch", wraps=repository.fetch) as fetch:
            with self.assertRaisesRegex(BackupError, "Unsafe path"):
                repository_import(repository, manifest["id"], destination)
            self.assertEqual(fetch.call_count, 1)
            self.assertEqual(fetch.call_args.args[0], key)
        self.assertFalse(destination.exists())
        self.assertFalse(list(self.root.glob(".bdm-batch-*")))

    def test_tamper_rejected_without_partial_import_or_overwrite(self):
        export_batch(self.data, 9, self.bundle)
        (self.bundle / "library/1/current.png").write_bytes(b"wrong pixels")
        received = self.root / "new-machine"
        with self.assertRaises(BackupError):
            import_batch(self.bundle, received)
        self.assertFalse(received.exists())
        received.mkdir()
        (received / "leave-alone").touch()
        with self.assertRaises(BackupError):
            import_batch(self.bundle, received)
        self.assertEqual(list(received.iterdir()), [received / "leave-alone"])

    def test_low_space_aborts_before_bulk_transfer(self):
        repository = FakeRepository()
        received = self.root / "new-machine"
        with patch("portable_batch.shutil.disk_usage") as usage:
            usage.return_value.free = 0
            with self.assertRaisesRegex(BackupError, "空间不足"):
                export_batch(self.data, 9, self.bundle)
            self.assertFalse(self.bundle.exists())
        manifest = export_batch(self.data, 9, self.bundle)
        with patch("portable_batch.shutil.disk_usage") as usage:
            usage.return_value.free = 0
            with self.assertRaisesRegex(BackupError, "空间不足"):
                import_batch(self.bundle, received)
            with self.assertRaisesRegex(BackupError, "空间不足"):
                repository_backup(self.bundle, repository)
        self.assertFalse(repository.objects)
        repository_backup(self.bundle, repository)
        with patch("portable_batch.shutil.disk_usage") as usage, \
                patch.object(repository, "fetch", wraps=repository.fetch) as fetch:
            usage.return_value.free = sum(i["size"] for i in manifest["files"].values()) - 1
            with self.assertRaisesRegex(BackupError, "空间不足"):
                repository_import(repository, manifest["id"], received)
            usage.assert_called_once_with(received.parent)
            self.assertEqual(fetch.call_count, 1)
            self.assertTrue(fetch.call_args.args[0].endswith(MANIFEST))
        self.assertFalse(received.exists())
        self.assertFalse(list(self.root.glob(".bdm-batch-*")))

    def test_backup_needs_only_one_object_or_catalog_workspace(self):
        # Sidecars make this batch larger than the space available for staging.
        for n in (1, 2):
            (self.data / "library" / str(n) / "current.txt").write_bytes(bytes([n]) * 131072)
        manifest = export_batch(self.data, 9, self.bundle)
        limit = max(2 * manifest["files"][DATABASE]["size"], 131072)
        self.assertGreater(sum(i["size"] for i in manifest["files"].values()), limit)
        repository = FakeRepository()
        upload = repository.upload

        def inspect_upload(key, path):
            self.assertEqual(path.parent.parent, self.bundle.parent)
            size = sum(p.stat().st_size for p in path.parent.rglob("*") if p.is_file())
            self.assertLessEqual(size, limit)
            upload(key, path)

        with patch("portable_batch.shutil.disk_usage") as usage, \
                patch.object(repository, "upload", side_effect=inspect_upload):
            usage.return_value.free = limit
            repository_backup(self.bundle, repository)
            usage.assert_called_once_with(self.bundle.parent)
        self.assertTrue(list(repository.objects)[-1].endswith(MANIFEST))
        self.assertEqual(file_info(self.bundle / DATABASE), manifest["files"][DATABASE])

    def test_backup_rechecks_snapshot_if_source_changes(self):
        manifest = export_batch(self.data, 9, self.bundle)
        repository = FakeRepository()
        fetch = repository.fetch

        def change_before_copy(*args, **kwargs):
            (self.bundle / "library/1/current.png").write_bytes(b"changed during upload")
            return fetch(*args, **kwargs)

        with patch.object(repository, "fetch", side_effect=change_before_copy):
            with self.assertRaisesRegex(BackupError, "checksum mismatch"):
                repository_backup(self.bundle, repository)
        self.assertNotIn(f"portable-batches/{manifest['id']}/{MANIFEST}", repository.objects)
        self.assertNotIn(b"changed during upload", repository.objects.values())
        self.assertFalse(list(self.root.glob(".bdm-batch-*")))

    def test_remote_restore_stages_on_destination_and_rechecks_download(self):
        manifest = export_batch(self.data, 9, self.bundle)
        repository = FakeRepository()
        repository_backup(self.bundle, repository)
        received = self.root / "target-volume" / "received"
        fetch = repository.fetch

        def corrupt_download(key, target, *args, **kwargs):
            self.assertTrue(target.is_relative_to(received.parent))
            result = fetch(key, target, *args, **kwargs)
            if not key.endswith(MANIFEST):
                target.write_bytes(b"incomplete")
            return result

        with patch.object(repository, "fetch", side_effect=corrupt_download):
            with self.assertRaisesRegex(BackupError, "checksum mismatch"):
                repository_import(repository, manifest["id"], received)
        self.assertFalse(list(received.parent.iterdir()))
        received.mkdir()
        with patch.object(repository, "fetch") as fetch:
            with self.assertRaises(BackupError):
                repository_import(repository, manifest["id"], received)
            fetch.assert_not_called()

    def test_extra_roots_use_a_collision_free_folder_under_library(self):
        names = ["catalog.sqlite3", "library/BDM-TRANSFERRED-ROOTS/current.png",
                 "library-1/entry/original.png", "library-2/entry/original.png"]
        result = imported_paths(names)
        self.assertEqual(result[names[1]], names[1])
        self.assertEqual(result[names[2]], "library/bdm-transferred-roots-1/library-1/entry/original.png")
        self.assertEqual(result[names[3]], "library/bdm-transferred-roots-1/library-2/entry/original.png")

    def test_in_flight_work_is_not_copied(self):
        with closing(sqlite3.connect(self.catalog)) as db, db:
            db.execute("UPDATE agent_work SET busy=1 WHERE id=22")
        with self.assertRaisesRegex(BackupError, "in-flight"):
            export_batch(self.data, 9, self.bundle)
        self.assertFalse(self.bundle.exists())


def png(path, seed):
    def chunk(name, value):
        return struct.pack(">I", len(value)) + name + value + struct.pack(">I", zlib.crc32(name + value))
    width, height = 832, 832
    pixels = bytearray()
    for y in range(height):
        pixels.append(0)
        for x in range(width):
            pixels.extend(((x + seed) % 256, (y * 3 + seed) % 256, (x + y * 2) % 256))
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b""))


@unittest.skipUnless(os.environ.get("BDM_TEST_BIN"), "requires the compiled BDM CLI")
class RealCatalogTests(unittest.TestCase):
    def cli(self, data, command, payload=None, output=None):
        binary = Path(os.environ["BDM_TEST_BIN"]).resolve()
        args = [str(binary), command, "--catalog", str(data / DATABASE), "--project-root",
                str(data), "--library-root", str(data / "library"), "--allow-writes"]
        if payload is not None:
            args += ["--input", "-"]
        if output:
            args += ["--output", str(output)]
        result = subprocess.run(args, input=json.dumps(payload), capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return json.loads(result.stdout)

    def test_exported_job_can_resume_with_compiled_bdm(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            source, bundle, received = (root / name for name in ("source", "bundle", "received"))
            (source / "library").mkdir(parents=True)
            self.cli(source, "init")
            with closing(sqlite3.connect(source / DATABASE)) as db, db:
                db.execute("INSERT INTO collections(category,tag) VALUES(0,'portable-fixture')")
            paths = [source / f"{n}.png" for n in (1, 2)]
            for n, path in enumerate(paths):
                png(path, n)
            assets = self.cli(source, "import_local", {
                "paths": [str(path) for path in paths], "collection_id": 1, "model": "test",
                "reason": "Offline portability fixture", "minimum_short_side": 800,
            })["items"]
            ids = [item["id"] for item in assets]
            self.assertEqual(len(ids), 2)
            # Move the second image and its associated files to an extra root.
            # The receiving Agent will still be opened with only received/library.
            extra = root / "extra"
            extra.mkdir()
            with closing(sqlite3.connect(source / DATABASE)) as db, db:
                raw = db.execute("SELECT metadata FROM media WHERE id=?", (ids[1],)).fetchone()[0]
                item = json.loads(raw)
                image_dir = Path(item["path"]).parent
                new_dir = extra / image_dir.name
                for key in ("path", "thumbnail"):
                    item[key] = str(new_dir / Path(item[key]).relative_to(image_dir))
                shutil.move(str(image_dir), new_dir)
                db.execute("UPDATE media SET metadata=? WHERE id=?", (json.dumps(item), ids[1]))
            job = self.cli(source, "job_submit", {
                "media_ids": ids, "mode": "curate", "request_id": "portable-ci-batch",
            })["job_id"]
            with closing(sqlite3.connect(source / DATABASE)) as db, db:
                db.execute("UPDATE agent_work SET stage='completed' WHERE media_id=?", (ids[0],))
                db.execute("UPDATE agent_work SET stage='annotation' WHERE media_id=?", (ids[1],))
                work_id = db.execute("SELECT id FROM agent_work WHERE media_id=?", (ids[1],)).fetchone()[0]
            manifest = export_batch(source, job, bundle, [extra])
            self.assertTrue(any(name.startswith("library-1/") for name in manifest["files"]))
            with closing(sqlite3.connect(bundle / DATABASE)) as copy, closing(sqlite3.connect(source / DATABASE)) as live:
                self.assertIsNone(copy.execute("SELECT 1 FROM bdm_catalog_evt_v1").fetchone())
                self.assertIsNotNone(live.execute("SELECT 1 FROM bdm_catalog_evt_v1").fetchone())
            shutil.rmtree(source)
            shutil.rmtree(extra)
            import_batch(bundle / MANIFEST, received)
            self.assertFalse((received / "library-1").exists())
            self.assertEqual(self.cli(received, "job_status", {"job_id": job})["state"], "paused")
            self.cli(received, "job_control", {"job_id": job, "action": "resume"})
            item = self.cli(received, "work_claim", {"job_id": job, "owner": "target-agent"})["items"][0]
            self.assertEqual((item["work_id"], item["stage"]), (work_id, "annotation"))
            output = root / "inspected.png"
            view = {key: item[key] for key in ("work_id", "lease_token", "generation", "expected_sha256")}
            self.cli(received, "work_view", view, output)
            self.assertTrue(output.read_bytes().startswith(b"\x89PNG"))
