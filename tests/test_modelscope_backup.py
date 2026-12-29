import json
import os
from contextlib import closing
from importlib.util import find_spec
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

PROJECT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(PROJECT / 'scripts'))
import modelscope_backup as backup

try:
    from modelscope_hub.errors import FileSizeMismatchError
except ModuleNotFoundError:
    FileSizeMismatchError = None


class ModelScopePathTests(unittest.TestCase):
    def test_manifest_uses_windows_rules_even_on_non_windows_hosts(self):
        info = {'size': 0, 'sha256': 'a' * 64}
        manifest = {'format': backup.VERSION, 'id': 'fixture', 'roots': ['root-0']}
        for path in (
            'library/CON', 'library/prn.TXT', 'library/Aux .jpg', 'library/NuL.tar.gz',
            'library/CONIN$/image.png', 'library/conout$.txt', 'library/cOm1.dat',
            'library/LPT9', 'library/COM¹', 'library/lpt².png', 'library/com³   .jpg',
            'library/a./b', 'library/a /b', 'library/./file', 'library/../file',
            'library//file', 'library/a/', 'library/drive:stream', r'library/a\b',
            'library/a\x00b', 'library/a\x1fb', 'library/a?', 'library/*', 'library/a|b',
            'library/a<b', 'library/a>b', 'library/a"b', 'library-1/file', '/library/file',
        ):
            manifest['files'] = {backup.DATABASE: info, path: info}
            with self.subTest(path=path), self.assertRaises(backup.BackupError):
                backup.validated_entries(manifest, 'fixture')
        files = {backup.DATABASE: info, 'library/图库/AUXiliary.jpg': info,
                 'library/COM10.raw_tags.txt': info, 'library/LPT20/.hidden': info}
        manifest['files'] = files
        self.assertEqual(backup.validated_entries(manifest, 'fixture'), files)

    def test_extended_path_preserves_drive_unc_and_already_extended_paths(self):
        for normal, extended in [
            (r'C:\BDM\file', r'\\?\C:\BDM\file'),
            (r'\\server\BDM\file', r'\\?\UNC\server\BDM\file'),
        ]:
            self.assertEqual(backup.windows_extended_path(normal), extended)
            self.assertEqual(backup.windows_extended_path(extended), extended)

    def test_readback_copies_a_long_sdk_temporary_file(self):
        payload = b'test original bytes'
        remote = backup.ModelScope.__new__(backup.ModelScope)
        remote.repo = 'owner/data'
        remote.revision = 'master'
        remote.not_found = KeyError
        remote.size_mismatch = ValueError

        def download_file(_repo, _repo_type, file_path, *, local_dir, **_options):
            partial = Path(local_dir) / (file_path + '.incomplete')
            if os.name == 'nt':
                self.assertTrue(str(partial).startswith('\\\\?\\'))
            self.assertGreater(len(str(partial)), 260)
            partial.parent.mkdir(parents=True)
            partial.write_bytes(payload)
            return partial.replace(partial.with_suffix(''))

        remote.api = SimpleNamespace(download_file=download_file)
        with TemporaryDirectory() as directory:
            parent = Path(directory)
            while len(str(parent)) < 200:
                parent /= 'nested-directory'
            parent.mkdir(parents=True)
            target = parent / 'original.jpg'
            key = 'catalog-originals/ab/' + 'a' * 64 + '.jpg'
            self.assertTrue(remote.fetch(key, target))
            self.assertEqual(target.read_bytes(), payload)
            self.assertEqual(list(parent.iterdir()), [target])


@unittest.skipIf(FileSizeMismatchError is None, 'Optional ModelScope SDK is required')
class ModelScopeRemoteTests(unittest.TestCase):
    def test_international_site_checks_tree_after_empty_response(self):
        expected = {'size': 12, 'sha256': 'a' * 64}
        key = backup.object_key(expected)
        path = f'bdm/{key}'
        with (TemporaryDirectory() as directory,
              patch.dict(os.environ, {'MODELSCOPE_BACKUP_SITE': 'modelscope.ai'}),
              patch('modelscope_hub.HubApi') as create_api):
            api = create_api.return_value
            api.get_repo.return_value.visibility = 'private'
            api.get_repo.return_value.gated = False
            api.download_file.side_effect = FileSizeMismatchError('Empty response')
            remote = backup.ModelScope('owner/data', 'master', 'test-token')
            create_api.assert_called_once_with(token='test-token', endpoint='https://www.modelscope.ai')
            target = Path(directory) / 'readback'
            api.legacy.list_repo_files.return_value = []
            self.assertFalse(remote.fetch(key, target, expected, missing_ok=True))
            api.legacy.list_repo_files.assert_called_once_with(
                'owner/data', 'dataset', revision='master', root='bdm/objects/aa',
            )
            api.legacy.list_repo_files.return_value = [{'Path': path}]
            with self.assertRaises(FileSizeMismatchError):
                remote.fetch(key, target, expected, missing_ok=True)
            with self.assertRaises(FileSizeMismatchError):
                remote.fetch(key, target, expected)


class MemoryDataset:
    def __init__(self):
        self.files = {}
        self.uploads = []
        self.fail_manifest = False

    def fetch(self, key, destination, info=None, *, missing_ok=False):
        if missing_ok and key not in self.files:
            return False
        destination.write_bytes(self.files[key])
        if self.fail_manifest and key.endswith('/backup.json'):
            destination.write_bytes(b'corrupt')
        if info is not None and backup.file_info(destination) != info:
            raise backup.BackupError('readback failed')
        return True

    def upload(self, key, source):
        self.uploads.append(key)
        self.files[key] = source.read_bytes()


class ModelScopeBackupTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.data = self.root / 'source'
        self.default_library = self.data / 'library'
        self.custom_library = self.root / '自定义目录'
        image = self.custom_library / 'originals' / 'media_1' / 'original.png'
        image.parent.mkdir(parents=True)
        thumbnail = image.with_name('thumb.jpg')
        archive = image.with_name('downloaded-original.png')
        for file, data in [(image, b'current'), (thumbnail, b'thumb'), (archive, b'source'),
                           (image.with_suffix('.raw_tags.txt'), b'raw'),
                           (image.with_suffix('.tags.txt'), b'tags'),
                           (image.with_suffix('.txt'), b'caption')]:
            file.write_bytes(data)
        (image.parent / 'unreferenced.png').write_bytes(b'excluded')
        self.image = image
        self.data.mkdir()
        self.db = sqlite3.connect(self.data / backup.DATABASE)
        self.addCleanup(self.db.close)
        for migration in sorted((PROJECT / 'crates/infrastructure/src/migrations').glob('*.sql')):
            self.db.executescript(migration.read_text(encoding='utf-8'))
        self.db.execute('PRAGMA journal_mode=WAL')
        item = {'path': str(image), 'thumbnail': str(thumbnail),
                'sha256': backup.digest(image), 'post': {'file_ext': 'png'},
                'source_sha256': backup.digest(archive)}
        with self.db:
            self.db.execute('INSERT INTO media (md5, metadata) VALUES (?, ?)', ('md5', json.dumps(item)))
            self.db.execute('INSERT INTO visual_features VALUES (1, ?, ?, ?)', ('dino', 'pHash', '[0.2]'))
            self.db.execute("INSERT INTO text_artifacts (media_id, kind, content, sha256, provenance, state) "
                            "VALUES (1, 'caption', 'caption', 'hash', 'manual', 'complete')")
        self.remote = MemoryDataset()

    def write(self):
        return backup.write_backup(self.data, [self.default_library, self.custom_library], self.remote)

    def test_pending_overwrite_blocks_backup_and_legacy_restore(self):
        # This table is created lazily in editing/overwrite.rs; finishing a
        # successful overwrite leaves it empty, not absent.
        self.db.execute("""CREATE TABLE overwrite_journal(
            media_id INTEGER PRIMARY KEY REFERENCES media(id),
            previous TEXT NOT NULL, image BLOB, thumbnail BLOB NOT NULL)""")
        version = self.write()
        latest = self.remote.files[backup.LATEST]
        self.remote.uploads.clear()
        pending = "INSERT INTO overwrite_journal SELECT id,metadata,NULL,x'01' FROM media"
        with self.db:
            self.db.execute(pending)
        with self.assertRaisesRegex(backup.BackupError, 'overwrite_journal'):
            self.write()
        self.assertEqual(self.remote.uploads, [])
        self.assertEqual(self.remote.files[backup.LATEST], latest)
        self.assertEqual(self.db.execute("SELECT thumbnail FROM overwrite_journal").fetchone(), (b'\x01',))

        # A legacy backup may be internally consistent but carry a pending
        # overwrite whose previous.path still points at another machine.
        key = f'backups/{version}/backup.json'
        manifest = json.loads(self.remote.files[key])
        files = manifest['files']
        catalog = self.root / 'legacy.sqlite3'
        catalog.write_bytes(self.remote.files[backup.object_key(files[backup.DATABASE])])
        with closing(sqlite3.connect(catalog)) as db, db:
            db.execute(pending)
        files[backup.DATABASE] = backup.file_info(catalog)
        self.remote.files[backup.object_key(files[backup.DATABASE])] = catalog.read_bytes()
        self.remote.files[key] = json.dumps(manifest).encode()
        target = self.root / 'legacy-restore'
        with self.assertRaisesRegex(backup.BackupError, 'overwrite_journal'):
            backup.restore(target, self.remote, version)
        self.assertFalse(target.exists())
        self.assertFalse(list(self.root.glob('.modelscope-restore-*')))

    def test_restore_clears_exact_schedule_schema_and_leaves_live_catalog_intact(self):
        schema = PROJECT / 'crates/infrastructure/src/agent/downloads/schema.sql'
        self.db.executescript(schema.read_text(encoding='utf-8'))
        with self.db:
            self.db.execute("INSERT INTO collections(id,tag,category) VALUES(4,'character',4)")
            self.db.execute("INSERT INTO ingest_jobs VALUES(5,4,'{}')")
            self.db.execute("INSERT INTO agent_downloads VALUES(5,'first','fingerprint','queued',0)")
            self.db.execute("""INSERT INTO agent_refresh_subscriptions
                VALUES(1,'scope',5,5,4,'safebooru',?,1800,0,'active',NULL)""", ('d' * 64,))
        version = self.write()
        target = self.root / 'restored-schedule'
        backup.restore(target, self.remote, version)
        with closing(sqlite3.connect(target / backup.DATABASE)) as copied:
            self.assertEqual(copied.execute("SELECT count(*) FROM agent_refresh_subscriptions").fetchone(), (0,))
            self.assertEqual(copied.execute("SELECT state FROM agent_downloads WHERE id=5").fetchone(), ('paused',))
            self.assertEqual(copied.execute("SELECT json_extract(metadata,'$.state') FROM ingest_jobs WHERE id=5").fetchone(), ('paused',))
        self.assertEqual(self.db.execute("SELECT state FROM agent_refresh_subscriptions").fetchone(), ('active',))

    def test_restore_and_reuse_objects(self):
        first = self.write()
        self.remote.uploads.clear()
        second = self.write()
        self.assertNotEqual(first, second)
        self.assertEqual(self.remote.uploads, [f'backups/{second}/backup.json', backup.LATEST])
        restored = self.root / 'restored'
        self.assertEqual(backup.restore(restored, self.remote, None), second)
        restored_image = restored / 'library-1' / self.image.relative_to(self.custom_library)
        self.assertEqual(restored_image.read_bytes(), b'current')
        self.assertEqual(restored_image.with_suffix('.txt').read_bytes(), b'caption')
        self.assertEqual(restored_image.with_name('downloaded-original.png').read_bytes(), b'source')
        self.assertFalse(restored_image.with_name('unreferenced.png').exists())
        db = sqlite3.connect(restored / backup.DATABASE)
        self.addCleanup(db.close)
        metadata = json.loads(db.execute('SELECT metadata FROM media').fetchone()[0])
        self.assertEqual(Path(metadata['path']), restored_image)
        self.assertEqual(db.execute('SELECT embedding FROM visual_features').fetchone()[0], '[0.2]')
        self.assertEqual(db.execute('SELECT content FROM text_artifacts').fetchone()[0], 'caption')

    def test_raw_backup_restore_rebases_held_image_without_lifting_guards(self):
        self.db.executescript('''
            CREATE TABLE agent_reviews(media_id INTEGER PRIMARY KEY REFERENCES media(id), decision TEXT, report TEXT);
            INSERT INTO agent_reviews VALUES(1,'recycled','{"recycle":{"batch_id":"fixture"}}');
        ''')
        guard = PROJECT / 'crates/infrastructure/src/agent/recycle/guard.sql'
        self.db.executescript(guard.read_text(encoding='utf-8'))
        expected_guards = backup.recycle_objects(self.db)
        version = self.write()
        restored = self.root / 'restored-recycle'
        self.assertEqual(backup.restore(restored, self.remote, version), version)
        db = sqlite3.connect(restored / backup.DATABASE)
        self.addCleanup(db.close)
        restored_image = restored / 'library-1' / self.image.relative_to(self.custom_library)
        self.assertEqual(Path(json.loads(db.execute('SELECT metadata FROM media').fetchone()[0])['path']),
                         restored_image)
        self.assertEqual(restored_image.read_bytes(), b'current')
        self.assertEqual(db.execute('SELECT decision,report FROM agent_reviews WHERE media_id=1').fetchone(),
                         ('recycled', '{"recycle":{"batch_id":"fixture"}}'))
        self.assertCountEqual(backup.recycle_objects(db), expected_guards)
        self.assertCountEqual(backup.recycle_objects(self.db), expected_guards)
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'restore_recycled_media_first'):
            db.execute("INSERT INTO deletion_journal VALUES(1,'legacy intent')")

    def test_raw_backup_refuses_unguarded_recycle_catalog(self):
        self.db.executescript('''
            CREATE TABLE agent_reviews(media_id INTEGER PRIMARY KEY REFERENCES media(id), decision TEXT);
            INSERT INTO agent_reviews VALUES(1,'recycled');
        ''')
        with self.assertRaisesRegex(backup.BackupError, 'Active recycle holds require'):
            self.write()
        self.assertEqual(self.remote.uploads, [])

    def test_failed_manifest_does_not_advance_latest(self):
        self.write()
        latest = self.remote.files[backup.LATEST]
        self.remote.fail_manifest = True
        with self.assertRaisesRegex(backup.BackupError, 'readback failed'):
            self.write()
        self.assertEqual(self.remote.files[backup.LATEST], latest)

    def test_lost_pointer_readback_can_be_rechecked_without_upload(self):
        self.write()
        prior = json.loads(self.remote.files[backup.LATEST])['id']
        fetch = self.remote.fetch

        def disconnected(key, *args, **kwargs):
            if key == backup.LATEST:
                raise OSError('injected offline readback')
            return fetch(key, *args, **kwargs)

        with patch.object(self.remote, 'fetch', side_effect=disconnected):
            with self.assertRaises(backup.PublicationUnconfirmed) as raised:
                self.write()
        new = raised.exception.backup_id
        self.assertNotEqual(prior, new)
        uploads = self.remote.uploads.copy()
        self.assertEqual(backup.backup_status(self.remote, new), {'status': 'verified', 'backup_id': new})
        self.assertEqual(backup.backup_status(self.remote, prior),
                         {'status': 'not_latest', 'backup_id': prior, 'latest_id': new})
        self.assertEqual(self.remote.uploads, uploads)
        for version in (prior, new):
            destination = self.root / ('restore-' + version)
            self.assertEqual(backup.restore(destination, self.remote, version), version)
            self.assertTrue((destination / backup.DATABASE).is_file())

    def test_lost_pointer_write_response_recovers_by_readback_only(self):
        upload = self.remote.upload

        def lost_response(key, source):
            upload(key, source)
            if key == backup.LATEST:
                raise OSError('injected lost acknowledgement')

        with patch.object(self.remote, 'upload', side_effect=lost_response):
            new = self.write()
        self.assertEqual(backup.backup_status(self.remote, new)['status'], 'verified')
        self.assertEqual(self.remote.uploads.count(backup.LATEST), 1)

    def test_pointer_not_written_stays_unconfirmed_until_read_only_check(self):
        upload = self.remote.upload

        def reject_pointer(key, source):
            if key == backup.LATEST:
                raise OSError('injected failed write')
            upload(key, source)

        with patch.object(self.remote, 'upload', side_effect=reject_pointer):
            with self.assertRaises(backup.PublicationUnconfirmed) as raised:
                self.write()
        new = raised.exception.backup_id
        uploads = self.remote.uploads.copy()
        self.assertEqual(backup.backup_status(self.remote, new), {'status': 'not_latest', 'backup_id': new})
        self.assertEqual(self.remote.uploads, uploads)

    def test_deleted_media_is_excluded_from_new_restore(self):
        first = self.write()
        self.db.execute('PRAGMA foreign_keys=ON')
        with self.db:
            self.db.execute('DELETE FROM media')
        self.write()
        restored = self.root / 'restored'
        backup.restore(restored, self.remote, None)
        self.assertEqual({path.name for path in restored.iterdir()}, {backup.DATABASE, 'library'})
        self.assertEqual(list((restored / 'library').iterdir()), [])
        previous = self.root / 'previous'
        backup.restore(previous, self.remote, first)
        self.assertTrue((previous / 'library-1' / self.image.relative_to(self.custom_library)).is_file())

    def test_corrupt_object_leaves_no_restored_directory(self):
        self.write()
        self.remote.files[backup.object_key(backup.file_info(self.image))] = b'corrupt'
        destination = self.root / 'restored'
        with self.assertRaisesRegex(backup.BackupError, 'readback failed'):
            backup.restore(destination, self.remote, None)
        self.assertFalse(destination.exists())

    @unittest.skipUnless(find_spec('filelock'), 'Optional ModelScope SDK dependency is required')
    def test_receive_reuses_a_version_and_preserves_previous_local_edits(self):
        self.remote.site = 'modelscope.ai'
        self.remote.repo = 'owner/data'
        inbox = self.root / 'received'
        first = self.write()
        version, directory = backup.receive_latest(inbox, self.remote)
        self.assertEqual(version, first)
        self.assertTrue((directory / backup.DATABASE).is_file())
        self.assertEqual(backup.backup_roots(directory), [directory / 'library', directory / 'library-1'])
        local_edit = directory / 'local-edit.txt'
        local_edit.write_text('keep', encoding='utf-8')
        self.assertEqual(backup.receive_latest(inbox, self.remote), (first, directory))

        second = self.write()
        self.remote.fail_manifest = True
        with self.assertRaisesRegex(backup.BackupError, 'readback failed'):
            backup.receive_latest(inbox, self.remote)
        self.remote.fail_manifest = False
        version, new_directory = backup.receive_latest(inbox, self.remote)
        self.assertEqual(version, second)
        self.assertNotEqual(new_directory, directory)
        self.assertEqual(local_edit.read_text(encoding='utf-8'), 'keep')

    def test_snapshot_removes_cached_and_deleted_lease_tokens(self):
        jobs = (PROJECT / 'crates/infrastructure/src/agent/jobs.rs').read_text(encoding='utf-8')
        schema = jobs[jobs.index('CREATE TABLE IF NOT EXISTS agent_jobs'):].split('";', 1)[0]
        token = 'lease-token-for-this-claim'
        deleted = 'token-from-an-earlier-claim'
        self.db.executescript(schema)
        self.db.execute('PRAGMA secure_delete=OFF')
        with self.db:
            self.db.execute("INSERT INTO agent_claims VALUES ('1', 'print', ?)", (token,))
            self.db.execute("INSERT INTO agent_claims VALUES ('2', 'print', ?)", (deleted,))
            self.db.execute("DELETE FROM agent_claims WHERE request_id='2'")
            self.db.execute("INSERT INTO desktop_edit_guard VALUES(1, 'local-editor-only', 999)")
            self.db.execute("INSERT INTO agent_handoff_wait VALUES(1, 1, 1)")
        self.write()
        latest = json.loads(self.remote.files[backup.LATEST])
        manifest = json.loads(self.remote.files[f'backups/{latest["id"]}/backup.json'])
        snapshot = self.remote.files[backup.object_key(manifest['files'][backup.DATABASE])]
        self.assertNotIn(token.encode(), snapshot)
        self.assertNotIn(deleted.encode(), snapshot)
        self.assertNotIn(b'local-editor-only', snapshot)
        saved = self.root / 'check-handoff.db'
        saved.write_bytes(snapshot)
        with closing(sqlite3.connect(saved)) as db:
            self.assertEqual(db.execute("SELECT * FROM agent_handoff_wait").fetchall(), [])
        self.assertEqual(self.db.execute("SELECT * FROM agent_handoff_wait").fetchall(), [(1, 1, 1)])
        self.assertEqual(self.db.execute('SELECT media_id FROM desktop_edit_guard').fetchone(), (1,))
        self.assertEqual(self.db.execute('SELECT response FROM agent_claims').fetchone()[0], token)

    def test_cli_uses_bdm_config_and_saved_token(self):
        config = self.root / 'modelscope.json'
        backup.save_settings(config, 'owner/old')
        backup.save_settings(config, 'owner/shared')
        self.assertEqual(json.loads(config.read_text(encoding='utf-8')), {'dataset_id': 'owner/shared'})
        with (patch.dict(backup.os.environ, {'MODELSCOPE_DATASET_ID': '', 'MODELSCOPE_TOKEN': ''}),
              patch.object(sys, 'argv', ['backup', '--config', str(config), 'check']),
              patch.object(backup, 'windows_token', return_value='dummy-token') as saved_token,
              patch.object(backup, 'ModelScope') as remote):
            backup.main()
        saved_token.assert_called_once_with('owner/shared')
        remote.assert_called_once_with('owner/shared', 'master', 'dummy-token')

    @unittest.skipUnless(os.name == 'nt', 'Rust extended Windows path spelling')
    def test_catalog_paths_written_by_native_windows_mcp_restore(self):
        item = json.loads(self.db.execute('SELECT metadata FROM media').fetchone()[0])
        for name in ('path', 'thumbnail'):
            item[name] = '\\\\?\\' + str(Path(item[name]).resolve())
        with self.db:
            self.db.execute('UPDATE media SET metadata=?', (json.dumps(item),))
        restored = self.root / 'restored-extended'
        version = backup.write_backup(self.data, [self.default_library, self.custom_library.resolve()], self.remote)
        self.assertEqual(backup.restore(restored, self.remote, None), version)
        relocated = restored / 'library-1' / self.image.relative_to(self.custom_library)
        self.assertEqual(relocated.read_bytes(), b'current')


if __name__ == '__main__':
    unittest.main()
