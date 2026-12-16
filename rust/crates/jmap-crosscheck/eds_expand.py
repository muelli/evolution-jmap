#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Expands each case `examples/ical_dump.rs` wrote with EDS
(`e_cal_recur_generate_instances_sync`), and compares the instants with
ical-rs's.

Usage: eds_expand.py <dump directory>. Exit status 1 on a difference.
"""

import json
import pathlib
import sys

import gi

gi.require_version("ECal", "2.0")
gi.require_version("ICalGLib", "3.0")
from gi.repository import ECal, ICalGLib  # noqa: E402


def series(calendar):
    """The first VEVENT without a RECURRENCE-ID."""
    event = calendar.get_first_component(ICalGLib.ComponentKind.VEVENT_COMPONENT)
    while event is not None:
        rid = event.get_recurrenceid()
        if rid is None or rid.is_null_time():
            return event
        event = calendar.get_next_component(ICalGLib.ComponentKind.VEVENT_COMPONENT)
    return None


def vtimezones(calendar):
    """Map TZID to ICalTimezone for every VTIMEZONE in `calendar`."""
    zones = {}
    comp = calendar.get_first_component(ICalGLib.ComponentKind.VTIMEZONE_COMPONENT)
    while comp is not None:
        tz = ICalGLib.Timezone.new()
        tz.set_component(comp.clone())
        tzid = tz.get_tzid()
        if tzid:
            zones[tzid] = tz
        comp = calendar.get_next_component(ICalGLib.ComponentKind.VTIMEZONE_COMPONENT)
    return zones


def expand(text, start, end):
    """The instance starts EDS places in [start, end), as Unix seconds."""
    calendar = ICalGLib.Component.new_from_string(text)
    if calendar is None:
        raise ValueError("invalid iCalendar text")
    zones = vtimezones(calendar)
    utc = ICalGLib.Timezone.get_utc_timezone()
    event = series(calendar)
    if event is None:
        return []

    # Keep resolved timezones alive for the transfer-none lookup callback.
    keepalive = list(zones.values())

    def resolve_tz(tzid, _user_data, _cancellable):
        if not tzid:
            return None
        if tzid in zones:
            return zones[tzid]
        if tzid == "UTC":
            return utc
        tz = ICalGLib.Timezone.get_builtin_timezone_from_tzid(tzid)
        if tz is None:
            tz = ICalGLib.Timezone.get_builtin_timezone(tzid)
        if tz is not None:
            keepalive.append(tz)
        return tz

    found = []

    def collect(_icomp, inst_start, _inst_end, _user_data, _cancellable):
        tz = inst_start.get_timezone() or utc
        found.append(inst_start.as_timet_with_zone(tz))
        return True

    t_start = ICalGLib.Time.new_from_timet_with_zone(start, False, utc)
    t_end = ICalGLib.Time.new_from_timet_with_zone(end, False, utc)
    ECal.recur_generate_instances_sync(
        event,
        t_start,
        t_end,
        collect,
        None,
        resolve_tz,
        None,
        utc,
        None,
    )
    return sorted(instant for instant in found if start <= instant < end)


def run(dump):
    """Expand every dumped case under `dump` and print differences."""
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
            print(
                f"{name}\teds(ours) {len(ours)}\tical-rs(orig) {len(theirs)}"
                f"\teds(orig) {len(orig)}"
                f"\tonly eds {sorted(set(ours) - set(theirs))[:5]}"
                f"\tonly ical-rs {sorted(set(theirs) - set(ours))[:5]}"
            )
    print(f"{len(cases)} cases, {differing} differ")
    return 1 if differing else 0


def main():
    return run(pathlib.Path(sys.argv[1]))


if __name__ == "__main__":
    sys.exit(main())
