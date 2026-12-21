# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of soak_disk.py: tell host disk exhaustion from a product defect.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import unittest
from unittest import mock

import soak_disk


class DiskFreeKibTest(unittest.TestCase):
    def test_disk_free_kib_reads_the_available_blocks_of_the_path(self):
        stat = mock.Mock(f_bavail=1024, f_frsize=4096)
        with mock.patch("os.statvfs", return_value=stat) as statvfs:
            free = soak_disk.disk_free_kib("/some/path")
        statvfs.assert_called_once_with("/some/path")
        self.assertEqual(free, 1024 * 4096 // 1024)


class LowDiskHintTest(unittest.TestCase):
    def test_no_samples_gives_no_hint(self):
        self.assertIsNone(soak_disk.low_disk_hint([], threshold_kib=1024))

    def test_a_last_sample_above_the_floor_gives_no_hint(self):
        self.assertIsNone(soak_disk.low_disk_hint([2000, 5000], threshold_kib=1024))

    def test_a_last_sample_at_or_below_the_floor_gives_a_hint(self):
        hint = soak_disk.low_disk_hint([5000, 1024], threshold_kib=1024)
        self.assertIsNotNone(hint)
        self.assertIn("1024", hint)
        self.assertIn("disk", hint)

    def test_the_hint_says_this_may_not_be_a_product_defect(self):
        hint = soak_disk.low_disk_hint([0], threshold_kib=1024)
        self.assertIn("not a product defect", hint)

    def test_an_earlier_low_sample_with_a_recovered_last_sample_gives_no_hint(self):
        self.assertIsNone(soak_disk.low_disk_hint([500, 5000], threshold_kib=1024))


if __name__ == "__main__":
    unittest.main()
