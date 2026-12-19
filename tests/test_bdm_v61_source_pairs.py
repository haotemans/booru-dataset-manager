"""Only private generated fixtures are used. No user-selected input or output path."""
from pathlib import Path
import tempfile
import unittest

from scripts import qa_v61_source_pairs as qa


class PairOracle(unittest.TestCase):
    def test_reopens_and_checks_every_original_and_caption_then_rejects_two_swaps(self):
        with tempfile.TemporaryDirectory(prefix='bdm-v61-r2-oracle-') as tmp:
            root = Path(tmp) / 'sources'
            frozen = qa.make_fixture(root)
            receipt = qa.verify(root, frozen)
            self.assertEqual(receipt['physically_distinct_files'], 2048)
            self.assertEqual(receipt['pairs'], 1024)
            self.assertEqual(receipt['scope'], 'reopened-generated-sources-only')
            a, b = qa.members(root, 1), qa.members(root, 2)
            for idx in (0, 1):
                first, second = a[idx], b[idx]
                left, right = first.read_bytes(), second.read_bytes()
                self.assertNotEqual(left, right)
                first.write_bytes(right)
                second.write_bytes(left)
                with self.assertRaisesRegex(ValueError, 'pair hash changed'):
                    qa.verify(root, frozen)
                second.write_bytes(right)
                first.write_bytes(left)
            self.assertEqual(qa.verify(root, frozen), receipt)
            with self.assertRaises(FileExistsError):
                qa.make_fixture(root)
            print(receipt)


if __name__ == '__main__':
    unittest.main()
