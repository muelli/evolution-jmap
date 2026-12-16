# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Synthetic mouse clicks through XTest, with no delay between the events.

at-spi2-registryd sends a double-click as four XTest requests with delays of
0, 1, 2 and 3 ms. For each delay, the X server stops reading the requests of
registryd for that time. Under load, with openbox, the second press and
release then sometimes never reach the window: 5 of 5800 double-clicks in a
plain X client. Evolution then does not open the event editor. With no
delays, 0 of 5500 were lost; without openbox, also 0 of 5500. So this module
sends the events itself, in one batch, with no delay.
"""

import ctypes
import ctypes.util


class XTestError(RuntimeError):
    pass


def _load(name):
    path = ctypes.util.find_library(name)
    if path is None:
        raise XTestError(f"lib{name} not found")
    return ctypes.CDLL(path)


class Xlib:
    """The Xlib and XTest calls that a click needs."""

    def __init__(self):
        self.x11 = _load("X11")
        self.xtst = _load("Xtst")
        self.x11.XOpenDisplay.restype = ctypes.c_void_p
        self.x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        self.x11.XDefaultScreen.argtypes = [ctypes.c_void_p]
        self.x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
        self.x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
        self.xtst.XTestFakeMotionEvent.argtypes = [
            ctypes.c_void_p,
            ctypes.c_int,
            ctypes.c_int,
            ctypes.c_int,
            ctypes.c_ulong,
        ]
        self.xtst.XTestFakeButtonEvent.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint,
            ctypes.c_int,
            ctypes.c_ulong,
        ]

    def open(self):
        display = self.x11.XOpenDisplay(None)
        if not display:
            raise XTestError("cannot open the X display (is DISPLAY set?)")
        return display

    def screen(self, display):
        return self.x11.XDefaultScreen(display)

    def motion(self, display, screen, x, y, delay):
        self.xtst.XTestFakeMotionEvent(display, screen, x, y, delay)

    def button(self, display, button, press, delay):
        self.xtst.XTestFakeButtonEvent(display, button, 1 if press else 0, delay)

    def sync(self, display):
        self.x11.XSync(display, 0)

    def close(self, display):
        self.x11.XCloseDisplay(display)


_xlib = None


def _default():
    global _xlib
    if _xlib is None:
        _xlib = Xlib()
    return _xlib


def click(x, y, button=1, count=1, xlib=None):
    """Move the pointer to (x, y), then press and release `button` `count` times.

    All events go in one batch with no delay. Return after the X server has
    read them.
    """
    xlib = xlib or _default()
    display = xlib.open()
    try:
        xlib.motion(display, xlib.screen(display), x, y, 0)
        for _ in range(count):
            xlib.button(display, button, True, 0)
            xlib.button(display, button, False, 0)
        xlib.sync(display)
    finally:
        xlib.close(display)
