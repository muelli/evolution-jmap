# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the workflow files: the nightly EDS jobs stay equal to the jobs of ci.yml.

Run: python3 -m unittest discover -s ci -p 'test_*.py'
"""

import pathlib
import re
import unittest

WORKFLOWS = pathlib.Path(__file__).resolve().parent.parent / ".github" / "workflows"
CONTAINER = re.compile(r"^\s+container: (\S+)$", re.MULTILINE)
SCRIPT = re.compile(r"^\s+(?:- )?run: (ci/\S+\.sh)$", re.MULTILINE)


def job(workflow, name):
    """The text of one job of a workflow file."""
    text = (WORKFLOWS / workflow).read_text(encoding="utf-8")
    start = re.search(rf"^  {re.escape(name)}:$", text, re.MULTILINE)
    assert start, f"{workflow} has no job {name}"
    rest = text[start.end() :]
    end = re.search(r"^  [\w-]+:$", rest, re.MULTILINE)
    return rest[: end.start()] if end else rest


class NightlyJobs(unittest.TestCase):
    def test_the_matrix_container_is_the_container_of_ci_yml(self):
        pinned = CONTAINER.findall(job("ci.yml", "eds-version-matrix"))
        self.assertEqual(len(pinned), 1)
        self.assertIn("@sha256:", pinned[0])
        self.assertEqual(CONTAINER.findall(job("eds-runtime-nightly.yml", "eds-version-matrix")), pinned)

    def test_each_nightly_job_runs_the_scripts_of_its_ci_yml_job(self):
        for name in ("functional", "eds-version-matrix"):
            with self.subTest(job=name):
                scripts = SCRIPT.findall(job("ci.yml", name))
                self.assertTrue(scripts)
                nightly = job("eds-runtime-nightly.yml", name)
                for script in scripts:
                    self.assertIn(script, nightly)

    def test_a_failed_matrix_job_fails_the_nightly_run(self):
        self.assertNotIn("continue-on-error", job("eds-runtime-nightly.yml", "eds-version-matrix"))

    def test_a_test_step_that_hangs_ends_before_its_job(self):
        # The limit of the job cancels it, and then the report step does not run.
        for workflow, name in (
            ("eds-master.yml", "eds-master"),
            ("eds-runtime-nightly.yml", "functional"),
            ("eds-runtime-nightly.yml", "eds-version-matrix"),
        ):
            with self.subTest(job=name):
                limits = re.findall(r"^( +)timeout-minutes: (\d+)$", job(workflow, name), re.MULTILINE)
                self.assertEqual([len(indent) for indent, _ in limits], [4, 8])
                self.assertLess(int(limits[1][1]), int(limits[0][1]))


if __name__ == "__main__":
    unittest.main()
