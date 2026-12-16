# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the coverage trend report.

Run: python3 -m unittest discover -s ci -p 'test_*.py'
"""

import unittest

from coverage_trend import format_trend, parse_total
from test_workflows import job

SUMMARY = """\
Filename                      Regions    Missed Regions     Cover   Functions  Missed Functions  Executed       Lines      Missed Lines     Cover    Branches   Missed Branches     Cover
-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------
contact.rs                       2557                55    97.85%         334                 2    99.40%        2232                39    98.25%         604                45    92.55%
error.rs                            8                 0   100.00%           1                 0   100.00%           6                 0   100.00%           0                 0         -
-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------
TOTAL                            2565                55    97.86%         335                 2    99.40%        2238                39    98.26%         604                45    92.55%
"""

NO_BRANCHES_SUMMARY = """\
Filename    Regions    Missed Regions     Cover   Functions  Missed Functions  Executed       Lines      Missed Lines     Cover    Branches   Missed Branches     Cover
TOTAL            8                 0   100.00%           1                 0   100.00%           6                 0   100.00%           0                 0         -
"""


class ParseTotal(unittest.TestCase):
    def test_reads_the_four_cover_percentages_of_the_total_row(self):
        self.assertEqual(
            parse_total(SUMMARY),
            {"region": 97.86, "function": 99.40, "line": 98.26, "branch": 92.55},
        )

    def test_a_dash_for_branch_cover_is_none(self):
        self.assertEqual(
            parse_total(NO_BRANCHES_SUMMARY),
            {"region": 100.00, "function": 100.00, "line": 100.00, "branch": None},
        )

    def test_no_total_row_is_none(self):
        self.assertIsNone(parse_total("no such row here\n"))


class FormatTrend(unittest.TestCase):
    def test_first_run_has_no_previous_to_compare(self):
        current = {"region": 97.86, "function": 99.40, "line": 98.26, "branch": 92.55}
        report = format_trend(None, current)
        self.assertIn("No previous run", report)
        self.assertIn("98.26", report)

    def test_an_improved_line_shows_a_positive_delta(self):
        previous = {"region": 97.0, "function": 99.0, "line": 98.0, "branch": 92.0}
        current = {"region": 97.86, "function": 99.40, "line": 98.26, "branch": 92.55}
        report = format_trend(previous, current)
        self.assertIn("+0.26", report)
        self.assertNotIn("dropped", report)

    def test_a_dropped_line_is_flagged(self):
        previous = {"region": 97.86, "function": 99.40, "line": 98.26, "branch": 92.55}
        current = {"region": 97.86, "function": 99.40, "line": 97.00, "branch": 92.55}
        report = format_trend(previous, current)
        self.assertIn("-1.26", report)
        self.assertIn("dropped: line", report)

    def test_a_metric_with_no_branches_in_either_run_shows_no_delta(self):
        previous = {"region": 100.0, "function": 100.0, "line": 100.0, "branch": None}
        current = {"region": 100.0, "function": 100.0, "line": 100.0, "branch": None}
        report = format_trend(previous, current)
        self.assertIn("no branches", report)

    def test_a_metric_that_gains_branches_shows_no_delta(self):
        previous = {"region": 100.0, "function": 100.0, "line": 100.0, "branch": None}
        current = {"region": 100.0, "function": 100.0, "line": 100.0, "branch": 92.55}
        report = format_trend(previous, current)
        self.assertIn("92.55", report)
        self.assertNotIn("dropped: branch", report)


class CoverageJob(unittest.TestCase):
    def test_the_coverage_job_runs_the_trend_script_and_publishes_it(self):
        text = job("ci.yml", "coverage")
        self.assertIn("coverage_trend.py", text)
        self.assertIn("coverage-trend.txt", text)
        self.assertIn("actions: read", text)


if __name__ == "__main__":
    unittest.main()
