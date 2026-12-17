"""Group-reference regression tests; not a substitute for checking an actual release EXE."""
import struct
import unittest

from scripts import bdm_verify_pe_brand as brand


class GroupTests(unittest.TestCase):
    def setUp(self):
        self.rows = []
        self.icons = {}
        for index, size in enumerate(sorted(brand.SIZES), start=1):
            self.icons[index] = (brand.BRAND / f"{size}.png").read_bytes()
            self.rows.append([size % 256, size % 256, 0, 0, 1, 32, len(self.icons[index]), index])

    def check(self):
        group = struct.pack("<HHH", 0, 1, len(self.rows))
        group += b"".join(brand.GROUP_ENTRY.pack(*row) for row in self.rows)
        return brand.check_group(group, self.icons, brand.BRAND)

    def test_six_linked_resources(self):
        self.assertEqual(set(self.check()), brand.SIZES)

    def test_right_png_elsewhere_is_not_enough(self):
        self.icons[12] = self.icons[1]
        self.icons[1] = bytes(len(self.icons[1]))
        with self.assertRaisesRegex(ValueError, "16px"):
            self.check()

    def test_group_link_cannot_substitute_another_size(self):
        self.rows[3][-1] = self.rows[5][-1]
        with self.assertRaises(ValueError):
            self.check()

    def test_wrong_count_fails(self):
        self.rows.pop()
        with self.assertRaisesRegex(ValueError, "count"):
            self.check()

    def test_duplicate_size_fails(self):
        self.rows[1] = self.rows[0]
        with self.assertRaisesRegex(ValueError, "repeated"):
            self.check()
