#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Expands each case `examples/ical_dump.rs` wrote with libical, the library
EDS expands recurrences with, and compares the instants with ical-rs's.

Usage: libical_expand.py <dump directory>. Exit status 1 on a difference.
"""

import ctypes
import json
import pathlib
import sys

ICAL_VEVENT_COMPONENT = 4


class IcalTime(ctypes.Structure):
    _fields_ = [
        (name, ctypes.c_int)
        for name in ("year", "month", "day", "hour", "minute", "second", "is_date", "is_daylight")
    ] + [("zone", ctypes.c_void_p)]


class IcalSpan(ctypes.Structure):
    _fields_ = [("start", ctypes.c_int64), ("end", ctypes.c_int64), ("is_busy", ctypes.c_int)]


CALLBACK = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(IcalSpan), ctypes.c_void_p)

lib = ctypes.CDLL("libical.so.3")
lib.icalcomponent_new_from_string.restype = ctypes.c_void_p
lib.icalcomponent_new_from_string.argtypes = [ctypes.c_char_p]
lib.icalcomponent_free.argtypes = [ctypes.c_void_p]
for name in ("icalcomponent_get_first_component", "icalcomponent_get_next_component"):
    getattr(lib, name).restype = ctypes.c_void_p
    getattr(lib, name).argtypes = [ctypes.c_void_p, ctypes.c_int]
lib.icalcomponent_get_recurrenceid.restype = IcalTime
lib.icalcomponent_get_recurrenceid.argtypes = [ctypes.c_void_p]
lib.icaltime_is_null_time.argtypes = [IcalTime]
lib.icalcomponent_foreach_recurrence.argtypes = [
    ctypes.c_void_p, IcalTime, IcalTime, CALLBACK, ctypes.c_void_p]
lib.icaltimezone_get_utc_timezone.restype = ctypes.c_void_p
lib.icaltime_from_timet_with_zone.restype = IcalTime
lib.icaltime_from_timet_with_zone.argtypes = [ctypes.c_int64, ctypes.c_int, ctypes.c_void_p]


def series(calendar):
    """The first VEVENT without a RECURRENCE-ID."""
    event = lib.icalcomponent_get_first_component(calendar, ICAL_VEVENT_COMPONENT)
    while event:
        if lib.icaltime_is_null_time(lib.icalcomponent_get_recurrenceid(event)):
            return event
        event = lib.icalcomponent_get_next_component(calendar, ICAL_VEVENT_COMPONENT)
    return None


def expand(text, start, end):
    """The instance starts libical places in [start, end), as Unix seconds."""
    calendar = lib.icalcomponent_new_from_string(text.encode())
    found = []

    @CALLBACK
    def collect(_component, span, _data):
        found.append(span.contents.start)

    utc = lib.icaltimezone_get_utc_timezone()
    event = series(calendar)
    if event:
        lib.icalcomponent_foreach_recurrence(
            event,
            lib.icaltime_from_timet_with_zone(start, 0, utc),
            lib.icaltime_from_timet_with_zone(end, 0, utc),
            collect,
            None,
        )
    lib.icalcomponent_free(calendar)
    return sorted(instant for instant in found if start <= instant < end)


def main():
    dump = pathlib.Path(sys.argv[1])
    differing = 0
    cases = sorted(dump.glob("*.json"))
    for path in cases:
        name = path.name[: -len(".json")]
        case = json.loads(path.read_text())
        ours = expand((dump / f"{name}.ours.ics").read_text(), case["from"], case["until"])
        orig = expand((dump / f"{name}.orig.ics").read_text(), case["from"], case["until"])
        theirs = sorted(i for i in case["theirs_orig"] if case["from"] <= i < case["until"])
        if ours != theirs:
            differing += 1
            print(f"{name}\tlibical(ours) {len(ours)}\tical-rs(orig) {len(theirs)}"
                  f"\tlibical(orig) {len(orig)}"
                  f"\tonly libical {sorted(set(ours) - set(theirs))[:5]}"
                  f"\tonly ical-rs {sorted(set(theirs) - set(ours))[:5]}")
    print(f"{len(cases)} cases, {differing} differ")
    return 1 if differing else 0


if __name__ == "__main__":
    sys.exit(main())
