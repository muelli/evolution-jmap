# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of xtest.py and of the click helpers of scenario.py.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import unittest
from types import SimpleNamespace
from unittest import mock

import scenario
import xtest


class FakeXlib:
    """Records the X calls of a click instead of sending them."""

    def __init__(self):
        self.calls = []

    def open(self):
        self.calls.append(("open",))
        return "display"

    def screen(self, display):
        return 0

    def motion(self, display, screen, x, y, delay):
        self.calls.append(("motion", x, y, delay))

    def button(self, display, button, press, delay):
        self.calls.append(("press" if press else "release", button, delay))

    def sync(self, display):
        self.calls.append(("sync",))

    def close(self, display):
        self.calls.append(("close",))


def node_at(x, y, width, height):
    extents = SimpleNamespace(x=x, y=y, width=width, height=height)
    component = SimpleNamespace(getExtents=lambda coords: extents)
    return SimpleNamespace(queryComponent=lambda: component)


class ClickTest(unittest.TestCase):
    def test_a_double_click_is_one_batch_with_no_delay(self):
        fake = FakeXlib()
        xtest.click(10, 20, count=2, xlib=fake)
        self.assertEqual(
            fake.calls,
            [
                ("open",),
                ("motion", 10, 20, 0),
                ("press", 1, 0),
                ("release", 1, 0),
                ("press", 1, 0),
                ("release", 1, 0),
                ("sync",),
                ("close",),
            ],
        )

    def test_the_display_closes_when_a_call_fails(self):
        fake = FakeXlib()
        fake.button = mock.Mock(side_effect=OSError("gone"))
        with self.assertRaises(OSError):
            xtest.click(1, 1, xlib=fake)
        self.assertEqual(fake.calls[-1], ("close",))


class ScenarioHelperTest(unittest.TestCase):
    """The helpers of scenario.py click through xtest.py, not through at-spi2-registryd."""

    def setUp(self):
        self.fake = FakeXlib()
        patcher = mock.patch.object(xtest, "_xlib", self.fake)
        patcher.start()
        self.addCleanup(patcher.stop)
        # at-spi2-registryd delays its XTest events; a call to it is a failure here.
        registry = mock.Mock()
        registry.generateMouseEvent.side_effect = AssertionError("clicked through at-spi")
        atspi = SimpleNamespace(Registry=registry, DESKTOP_COORDS=0)
        patcher = mock.patch.object(scenario, "pyatspi", atspi)
        patcher.start()
        self.addCleanup(patcher.stop)

    def buttons(self):
        return [call for call in self.fake.calls if call[0] in ("motion", "press", "release")]

    def test_double_click_presses_twice_at_the_centre_with_no_delay(self):
        node = node_at(100, 200, 40, 20)
        with mock.patch.object(scenario, "_settled_extents", lambda n: node.queryComponent().getExtents(0)):
            scenario.double_click(node)
        self.assertEqual(
            self.buttons(),
            [
                ("motion", 120, 210, 0),
                ("press", 1, 0),
                ("release", 1, 0),
                ("press", 1, 0),
                ("release", 1, 0),
            ],
        )

    def test_click_at_and_right_click_press_once(self):
        scenario.click_at(node_at(0, 0, 10, 10))
        scenario.right_click(node_at(0, 0, 10, 10))
        self.assertEqual(
            self.buttons(),
            [
                ("motion", 5, 5, 0),
                ("press", 1, 0),
                ("release", 1, 0),
                ("motion", 5, 5, 0),
                ("press", 3, 0),
                ("release", 3, 0),
            ],
        )


if __name__ == "__main__":
    unittest.main()
