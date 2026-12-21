# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of how scenario.py types text: key events, or AT-SPI EditableText.

Under Wayland, AT-SPI key events do not reach the application, but
EditableText does.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import unittest
from unittest import mock

import scenario


class Field:
    """An editable text node that records how its text changes."""

    def __init__(self, text=""):
        self.text = text
        self.focused = False
        self.contents_set = []

    def queryComponent(self):
        return mock.Mock(grabFocus=self.grab_focus)

    def grab_focus(self):
        self.focused = True
        return True

    def queryText(self):
        text = self.text
        return mock.Mock(characterCount=len(text), getText=lambda start, end: text[start:end])

    def queryEditableText(self):
        return mock.Mock(setTextContents=self.set_contents, deleteText=self.delete)

    def set_contents(self, text):
        self.contents_set.append(text)
        self.text = text
        return True

    def delete(self, start, end):
        self.text = self.text[:start] + self.text[end:]
        return True


class KeysReachTheApplicationTest(unittest.TestCase):
    def reach(self, **env):
        with mock.patch.dict(scenario.os.environ, env, clear=True):
            return scenario.keys_reach_the_application()

    def test_an_x_session_takes_key_events(self):
        self.assertTrue(self.reach(DISPLAY=":96"))

    def test_a_wayland_session_takes_no_key_events(self):
        self.assertFalse(self.reach(XDG_SESSION_TYPE="wayland", DISPLAY=":0", WAYLAND_DISPLAY="wayland-0"))

    def test_a_wayland_display_with_no_x_display_takes_no_key_events(self):
        self.assertFalse(self.reach(WAYLAND_DISPLAY="wayland-1"))

    def test_the_switch_overrides_the_session(self):
        self.assertTrue(self.reach(WAYLAND_DISPLAY="wayland-1", GUI_SCENARIO_TEXT_INPUT="keys"))
        self.assertFalse(self.reach(DISPLAY=":96", GUI_SCENARIO_TEXT_INPUT="atspi"))

    def test_an_unknown_switch_value_fails(self):
        with self.assertRaises(scenario.ScenarioFailure):
            self.reach(DISPLAY=":96", GUI_SCENARIO_TEXT_INPUT="typewriter")


class TypingTest(unittest.TestCase):
    def setUp(self):
        self.pyatspi = mock.Mock(KEY_STRING="KEY_STRING")
        self.sent = []

        def generate(keycode, text, kind):
            self.sent.append(text)
            self.field.text += text

        self.pyatspi.Registry.generateKeyboardEvent.side_effect = generate
        for name, value in (("pyatspi", self.pyatspi), ("say", lambda text: None)):
            patcher = mock.patch.object(scenario, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        patcher = mock.patch.object(scenario.time, "sleep", lambda seconds: None)
        patcher.start()
        self.addCleanup(patcher.stop)

    def mode(self, value):
        patcher = mock.patch.dict(scenario.os.environ, {"GUI_SCENARIO_TEXT_INPUT": value})
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_set_text_types_keys_in_an_x_session(self):
        self.mode("keys")
        self.field = Field("old")
        scenario.set_text(self.field, "new")
        self.assertEqual(self.field.text, "new")
        self.assertEqual(self.sent, ["new"])
        self.assertEqual(self.field.contents_set, [])

    def test_set_text_sets_the_contents_under_wayland(self):
        self.mode("atspi")
        self.field = Field("old")
        scenario.set_text(self.field, "new")
        self.assertEqual(self.field.text, "new")
        self.assertEqual(self.field.contents_set, ["new"])
        self.assertEqual(self.sent, [])
        self.assertTrue(self.field.focused)

    def test_type_password_sends_small_chunks_in_an_x_session(self):
        self.mode("keys")
        self.field = Field()
        scenario.type_password(self.field, "secret-pw")
        self.assertEqual(self.sent, ["secr", "et-p", "w"])
        self.assertTrue(self.field.focused)

    def test_type_password_sets_the_contents_under_wayland(self):
        self.mode("atspi")
        self.field = Field()
        scenario.type_password(self.field, "secret-pw")
        self.assertEqual(self.field.contents_set, ["secret-pw"])
        self.assertEqual(self.sent, [])
        self.assertTrue(self.field.focused)


if __name__ == "__main__":
    unittest.main()
