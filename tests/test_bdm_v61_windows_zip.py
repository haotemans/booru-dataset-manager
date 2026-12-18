"""Private generated package layout only; never executes the fake PE binary."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from zipfile import ZipFile

from scripts import bdm_windows_package as pkg, qa_v61_windows_zip as gate


class OfficialGate(unittest.TestCase):
    def setUp(self):
        box = tempfile.TemporaryDirectory(prefix='bdm-tst-zip-')
        self.addCleanup(box.cleanup)
        self.root = Path(box.name)
        self.build = dict(repository='haotemans/booru-dataset-manager', commit='a'*40, head='a'*40,
                          event='push', attempt=1, run_id=32)

    def archive(self, name='test.zip', extra=None, omit=None):
        path = self.root / name
        pe = b'MZ' + bytes(58) + (64).to_bytes(4, 'little') + b'PE\0\0\x64\x86' + bytes(18) + b'\x0b\x02'
        with ZipFile(path, 'w') as z:
            lines = ''
            for member in pkg.PAYLOAD:
                raw = (pe if member in pkg.EXES else
                       json.dumps(self.build).encode() if member == 'BUILD.json' else b'')
                if omit != member:
                    z.writestr(member, raw)
                lines += f'{hashlib.sha256(raw).hexdigest()}  {member}\n'
            z.writestr('SHA256SUMS', lines)
            if extra:
                z.writestr(extra, b'')
        return path

    def test_valid_layout_never_claims_a_gui_or_physical_result(self):
        path = self.archive()
        result = gate.inspect(path, pkg.sha256(path), self.build)
        self.assertEqual(result['physical_acceptance'], 'NOT_TESTED')
        self.assertNotIn('cli_fixture', result)
        self.assertEqual(result['build'], self.build)

    def test_wrong_run_wrong_hash_and_unexpected_entry_rejected(self):
        path = self.archive()
        for digest, build in [('b'*64, self.build), (pkg.sha256(path), dict(self.build, attempt=2))]:
            with self.assertRaises(ValueError):
                gate.inspect(path, digest, build)
        for path in [self.archive('extra.zip', extra='../unrelated'), self.archive('missing.zip', omit='bdm.exe')]:
            with self.assertRaises(ValueError):
                gate.inspect(path, pkg.sha256(path), self.build)


if __name__ == '__main__':
    unittest.main()
