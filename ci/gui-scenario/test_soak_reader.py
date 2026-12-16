# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of soak_reader.py: a failed reader action does not end the soak run.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import unittest

import soak_reader


class Failure(Exception):
    """The ScenarioFailure of the scenario module."""


class AtspiTimeout(Exception):
    """A GLib.GError "timeout from dbind" of AT-SPI, as on 2026-12-13."""


def reader(outcomes, limit=3):
    """A reader whose actions raise or return in the order of `outcomes`."""
    actions = iter(outcomes)
    reports = []

    def act():
        outcome = next(actions)
        if outcome is not None:
            raise outcome

    made = soak_reader.Reader(act, (Failure, AtspiTimeout), lambda count, text: reports.append((count, text)),
                              Failure, limit)
    return made, reports


class ReaderTest(unittest.TestCase):
    def test_an_atspi_timeout_is_a_reader_error_and_the_run_goes_on(self):
        made, reports = reader([AtspiTimeout("atspi_error: timeout from dbind (1)"), None])
        made.step()
        made.step()
        self.assertEqual(made.errors, ["atspi_error: timeout from dbind (1)"])
        self.assertEqual(made.actions, 1)
        self.assertEqual(reports, [(1, "atspi_error: timeout from dbind (1)")])

    def test_an_error_of_another_type_ends_the_run(self):
        made, _ = reader([KeyError("bug in the script")])
        with self.assertRaises(KeyError):
            made.step()

    def test_errors_in_a_row_up_to_the_limit_end_the_run(self):
        made, _ = reader([Failure("a"), AtspiTimeout("b"), AtspiTimeout("c")])
        made.step()
        made.step()
        with self.assertRaises(Failure) as raised:
            made.step()
        self.assertIn("3 reader actions in a row failed", str(raised.exception))
        self.assertIn("c", str(raised.exception))

    def test_a_good_action_resets_the_count_of_errors_in_a_row(self):
        made, _ = reader([Failure("a"), Failure("b"), None, Failure("c"), Failure("d"), None])
        for _ in range(6):
            made.step()
        self.assertEqual(len(made.errors), 4)
        self.assertEqual(made.actions, 2)


if __name__ == "__main__":
    unittest.main()
