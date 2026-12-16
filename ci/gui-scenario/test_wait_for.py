# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the timeout text of scenario.wait_for.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import unittest
from unittest import mock

import scenario


class Probe:
    """A probe that gives each value of `steps` in turn, then repeats the last one."""

    def __init__(self, *steps):
        self.steps = list(steps)

    def __call__(self):
        step = self.steps.pop(0) if len(self.steps) > 1 else self.steps[0]
        if isinstance(step, Exception):
            raise step
        return step


class WaitForTimeoutTextTest(unittest.TestCase):
    def setUp(self):
        patcher = mock.patch.object(scenario, "POLL_SECONDS", 0.01)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.evolution = mock.patch.object(scenario, "evolution", lambda: object())
        self.evolution.start()
        self.addCleanup(self.evolution.stop)

    def failure(self, probe, **kwargs):
        with self.assertRaises(scenario.ScenarioFailure) as raised:
            scenario.wait_for(probe, "the thing", timeout=0.1, **kwargs)
        return str(raised.exception)

    def test_an_error_of_the_last_probe_is_the_last_error(self):
        text = self.failure(Probe(None, AttributeError("gone")))
        self.assertIn("the thing (last error: AttributeError('gone'))", text)

    def test_an_error_of_an_earlier_probe_is_not_called_the_last_error(self):
        text = self.failure(Probe(AttributeError("gone"), None))
        self.assertNotIn("last error", text)
        self.assertIn("earlier error: AttributeError('gone')", text)

    def test_the_text_names_what_the_last_probe_saw(self):
        text = self.failure(Probe(None), seen=lambda: "cells ['On This Computer']")
        self.assertIn("saw: cells ['On This Computer']", text)

    def test_an_error_of_the_seen_callback_does_not_hide_the_timeout(self):
        def seen():
            raise RuntimeError("no node")

        text = self.failure(Probe(None), seen=seen)
        self.assertIn("timed out after 0.1s: the thing", text)

    def test_the_text_says_when_evolution_does_not_answer(self):
        with mock.patch.object(scenario, "evolution", lambda: None):
            text = self.failure(Probe(None))
        self.assertIn("Evolution does not answer over AT-SPI", text)

    def test_an_answering_evolution_adds_nothing(self):
        text = self.failure(Probe(None))
        self.assertEqual(text, "timed out after 0.1s: the thing")


class MenuItemChildTest(unittest.TestCase):
    """The child process of menu_item finds the item again after a missed AT-SPI answer."""

    def test_a_missed_answer_of_evolution_does_not_lose_the_activation(self):
        root, entry, ran = object(), object(), []
        answers = [None, root]

        def evolution():
            return answers.pop(0) if len(answers) > 1 else answers[0]

        def menu_entry(node, path):
            if node is None:
                raise AttributeError("'NoneType' object has no attribute 'childCount'")
            return entry if path == "View/Window/Contacts" else None

        with mock.patch.multiple(
            scenario,
            POLL_SECONDS=0.01,
            evolution=evolution,
            _menu_entry=menu_entry,
            do_action=lambda node, action_name=None: ran.append(node),
        ):
            scenario._activate_menu_item("View/Window/Contacts", "")
        self.assertEqual(ran, [entry])

    def test_the_action_runs_once(self):
        root, entry, ran = object(), object(), []
        with mock.patch.multiple(
            scenario,
            POLL_SECONDS=0.01,
            evolution=lambda: root,
            _menu_entry=lambda node, path: entry,
            do_action=lambda node, action_name=None: ran.append(node),
        ):
            scenario._activate_menu_item("File/New/Contact", "")
        self.assertEqual(ran, [entry])


if __name__ == "__main__":
    unittest.main()
