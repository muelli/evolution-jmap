# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of failure_note.py.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import tempfile
import unittest

from failure_note import annotation, reason


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


class ReasonTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.out = self.dir.name

    def test_the_fail_line_of_the_scenario_is_the_reason(self):
        write(
            os.path.join(self.out, "transcript.txt"),
            "[13:01:30] open the editor\n"
            "[13:02:30] FAIL: timed out after 60s: the editor 'Appointment'\n"
            "[13:02:31] cleanup\n",
        )
        self.assertEqual(
            reason(self.out), "timed out after 60s: the editor 'Appointment'"
        )

    def test_a_traceback_gives_its_last_line(self):
        write(
            os.path.join(self.out, "transcript.txt"),
            "[13:01:30] wait\n"
            "Traceback (most recent call last):\n"
            '  File "x.py", line 1, in <module>\n'
            "AttributeError: 'NoneType' object has no attribute 'childCount'\n\n",
        )
        self.assertEqual(
            reason(self.out),
            "AttributeError: 'NoneType' object has no attribute 'childCount'",
        )

    def test_each_instance_names_its_own_reason(self):
        write(os.path.join(self.out, "alice", "transcript.txt"), "[1] alice: PASS\n")
        write(os.path.join(self.out, "bob", "transcript.txt"), "[1] FAIL: no invite\n")
        self.assertEqual(reason(self.out), "bob: no invite")

    def test_a_crash_backtrace_in_the_evolution_log_is_named(self):
        write(os.path.join(self.out, "transcript.txt"), "[1] FAIL: timed out after 60s: x\n")
        write(
            os.path.join(self.out, "evolution.log"),
            "start\n\n===EVOLUTION-CRASH-BACKTRACE===\nThread 1 (Thread 0x1 (LWP 7)):\n",
        )
        self.assertEqual(
            reason(self.out),
            "timed out after 60s: x (Evolution crashed: backtrace in evolution.log)",
        )

    def test_a_log_with_no_backtrace_adds_nothing(self):
        write(os.path.join(self.out, "transcript.txt"), "[1] FAIL: timed out after 60s: x\n")
        write(os.path.join(self.out, "evolution.log"), "start\nGtk-WARNING: y\n")
        self.assertEqual(reason(self.out), "timed out after 60s: x")

    def test_no_transcript_says_so(self):
        self.assertEqual(reason(self.out), "no transcript")


class AnnotationTest(unittest.TestCase):
    def test_the_line_is_a_workflow_error_command(self):
        self.assertEqual(
            annotation("event-colour", "timed out"),
            "::error title=GUI scenario event-colour failed::timed out",
        )

    def test_percent_and_line_breaks_are_escaped(self):
        self.assertEqual(
            annotation("a", "100% done\r\nnext"),
            "::error title=GUI scenario a failed::100%25 done%0D%0Anext",
        )

    def test_the_title_escapes_its_own_separators(self):
        self.assertEqual(
            annotation("a,b:c", "x"),
            "::error title=GUI scenario a%2Cb%3Ac failed::x",
        )


if __name__ == "__main__":
    unittest.main()
