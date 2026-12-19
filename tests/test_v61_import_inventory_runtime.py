"""Characterize the three legitimate sidecars mistaken for originals by the first QA counter."""
from collections import Counter
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from scripts.qa_v61_import import child_env, materialize, sha


@unittest.skipUnless(os.getenv('BDM_TEST_BIN'), 'Supply a trusted BDM_TEST_BIN')
class ManagedInventory(unittest.TestCase):
    def test_six_real_cli_packages_contain_six_image_originals_not_twenty_four(self):
        binary = Path(os.environ['BDM_TEST_BIN']).resolve(strict=True)
        with tempfile.TemporaryDirectory(prefix='bdm-inventory-fixture-') as tmp:
            root = Path(tmp).resolve()
            src, lib = root / 'sources', root / 'lib'
            src.mkdir()
            lib.mkdir()
            corpus = materialize(src)
            selected = [corpus[i] for i in (0, 1, 2, 3, 4, 8)]
            def call(op, args):
                cmd = [binary, op, '--catalog', root/'case.db', '--project-root', root,
                       '--library-root', lib, '--input', '-', '--allow-writes']
                p = subprocess.run(cmd, input=json.dumps(args).encode(), cwd=root, env=child_env(root),
                                   capture_output=True, timeout=45)
                self.assertEqual(p.returncode, 0)
                return json.loads(p.stdout)
            self.assertTrue(call('init', {})['initialized'])
            result = call('import_local', dict(collection='fixture', reason='fixture', model='offline',
                          minimum_short_side=1, flatten_transparency=False, paths=[str(r.path) for r in selected]))
            self.assertEqual(result['imported_count'], 6)
            old = list((lib/'originals').glob('*/original.*'))
            self.assertEqual(len(old), 24)
            self.assertEqual(Counter(p.name for p in old if p.suffix == '.txt'),
                             {'original.txt': 6, 'original.raw_tags.txt': 6, 'original.tags.txt': 6})
            self.assertEqual({sha(p.read_bytes()) for p in old if p.suffix in ('.png', '.jpg', '.webp')},
                             {r.digest for r in selected})
            self.assertEqual(len(list((lib/'originals').glob('*/preview.png'))), 6)
