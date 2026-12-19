"""Independent public-CLI replay with stale editor and two datasets. Only private generated data.

BDM_TEST_BIN must identify a trusted build. Each operation uses a fresh process.
"""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import unittest
from contextlib import closing
from scripts.qa_v61_import import child_env, png, sha


@unittest.skipUnless(os.environ.get('BDM_TEST_BIN'), 'Supply a trusted BDM_TEST_BIN')
class CaptionRace(unittest.TestCase):
    def test_bilingual_saved_text_survives_stale_editor_and_media_reuse(self):
        with tempfile.TemporaryDirectory(prefix='bdm-caption-fixture-') as temp:
            root = Path(temp).resolve()
            lib, db = root / 'lib', root / 'case.db'
            lib.mkdir()
            binary = Path(os.environ['BDM_TEST_BIN']).resolve(strict=True)

            def call(op, args, write=False, ok=True):
                cmd = [binary, op, '--catalog', db, '--project-root', root, '--library-root', lib, '--input', '-']
                if write:
                    cmd.append('--allow-writes')
                proc = subprocess.run(cmd, input=json.dumps(args).encode(), cwd=root, env=child_env(root),
                                      capture_output=True, timeout=45)
                self.assertEqual(proc.returncode, 0 if ok else 2, (op, proc.stderr[:160], proc.stdout[:300]))
                return json.loads(proc.stdout)

            def dataset(action, write=False, ok=True, **args):
                return call('dataset', dict(action=action, **args), write=write, ok=ok)

            call('init', {}, True)
            a = root / '甲.png'
            b = root / '乙.png'
            raw = png(42, 32, 32)
            for p, text in [(a, '角色: 雪・桥\r\n'), (b, 'Two figures. 左の文字は「雲」。\r\n')]:
                p.write_bytes(raw)
                p.with_suffix('.txt').write_bytes(text.encode())

            def ingest(path):
                return call('import_local', dict(paths=[str(path)], collection='synthetic', minimum_short_side=1,
                            flatten_transparency=False, model='offline', reason='fixture'), True)

            res = ingest(a)
            mid = res['items'][0]['id']
            members = []
            for name in ('角色', '画师'):
                did = dataset('create', True, metadata={'name': name})['dataset_id']
                dataset('members', True, dataset_id=did, expected_revision=1, add=[mid])
                members.append(dict(dataset_id=did, media_id=mid, kind='caption'))
            current = dataset('member_text', **members[0])
            expected = dict(expected_revision=current['revision'], expected_text_revision=current['text_revision'])
            manual = 'Left: 雪; 右は「雲」。 Café.'
            dataset('set_member_text', True, **members[0], **expected, text=dict(mode='custom', content=manual))
            rejected = dataset('set_member_text', True, False, **members[0], **expected,
                               text=dict(mode='custom', content='stale draft'))
            self.assertEqual(rejected['code'], 'dataset_conflict')
            self.assertEqual(ingest(b)['duplicate_count'], 1)
            self.assertEqual(dataset('member_text', **members[0])['effective_text'], manual)
            self.assertEqual(dataset('member_text', **members[1])['mode'], 'inherit')
            self.assertEqual(a.with_suffix('.txt').read_bytes(), '角色: 雪・桥\r\n'.encode())
            self.assertEqual(b.with_suffix('.txt').read_bytes(), 'Two figures. 左の文字は「雲」。\r\n'.encode())
            self.assertEqual(a.read_bytes(), raw)
            self.assertEqual(b.read_bytes(), raw)
            self.assertEqual([sha(p.read_bytes()) for p in lib.glob('originals/*/original.png')], [sha(raw)])
            with closing(sqlite3.connect(db.as_uri() + '?mode=ro', uri=True)) as conn:
                self.assertEqual(conn.execute('PRAGMA quick_check').fetchall(), [('ok',)])
                self.assertEqual(conn.execute('PRAGMA foreign_key_check').fetchall(), [])


if __name__ == '__main__':
    unittest.main()
