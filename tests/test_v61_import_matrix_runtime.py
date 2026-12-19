"""Run the offline 1,000-input matrix with the actual built CLI in the Linux runtime CI job."""
import os
from pathlib import Path
import unittest

from scripts.qa_v61_import import run


@unittest.skipUnless(os.getenv('BDM_TEST_BIN'), 'Supply a trusted BDM_TEST_BIN')
class ImportMatrix(unittest.TestCase):
    def test_thousand_synthetic_paths_with_exact_hash_and_disposition(self):
        receipt = run(Path(os.environ['BDM_TEST_BIN']).resolve(strict=True))
        self.assertEqual(receipt['samples'], 1000)
        self.assertEqual(receipt['preflight'], {'invalid_image': 60, 'new': 881,
                                                'managed_duplicate': 39, 'batch_duplicate': 20})
        self.assertEqual(receipt['originals'], 882)
        self.assertEqual(receipt['absent_txt'], 20)
        self.assertEqual(receipt['empty_txt'], 20)
        self.assertEqual(receipt['physical_acceptance'], 'NOT_TESTED')
        print(receipt)


if __name__ == '__main__':
    unittest.main()
