#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Unit tests for eds_expand.py against EDS e_cal_recur_generate_instances_sync."""

import contextlib
import datetime
import io
import json
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import eds_expand  # noqa: E402


def utc_epoch(year, month, day, hour=0, minute=0, second=0):
    return int(
        datetime.datetime(
            year, month, day, hour, minute, second, tzinfo=datetime.timezone.utc
        ).timestamp()
    )


class EdsExpandTests(unittest.TestCase):
    def test_unsynchronized_dtstart_is_included_as_first_instance(self):
        # Sunday 2026-05-03 does not match BYDAY=1MO; EDS still emits DTSTART
        # per RFC 5545 Section 3.8.5.3, matching ical-rs.
        ics = (
            "BEGIN:VCALENDAR\r\n"
            "VERSION:2.0\r\n"
            "BEGIN:VEVENT\r\n"
            "UID:unsync-dtstart@example.com\r\n"
            "DTSTART;VALUE=DATE:20260503\r\n"
            "DURATION:P1D\r\n"
            "RRULE:FREQ=MONTHLY;INTERVAL=3;BYDAY=1MO\r\n"
            "END:VEVENT\r\n"
            "END:VCALENDAR\r\n"
        )
        instants = eds_expand.expand(
            ics, utc_epoch(2026, 5, 1), utc_epoch(2027, 5, 5)
        )
        expected = [
            utc_epoch(2026, 5, 3),
            utc_epoch(2026, 5, 4),
            utc_epoch(2026, 8, 3),
            utc_epoch(2026, 11, 2),
            utc_epoch(2027, 2, 1),
            utc_epoch(2027, 5, 3),
        ]
        self.assertEqual(instants, expected)

    def test_repeated_fallback_hour_uses_second_occurrence_in_eds(self):
        # 2026-11-01 01:30 America/New_York occurs twice: 05:30Z (EDT) and 06:30Z (EST).
        # EDS delegates zone conversion to libical and places it at 06:30Z (EST).
        ics = (
            "BEGIN:VCALENDAR\r\n"
            "VERSION:2.0\r\n"
            "BEGIN:VEVENT\r\n"
            "UID:fallback-single@example.com\r\n"
            "DTSTART;TZID=America/New_York:20261101T013000\r\n"
            "DURATION:PT1H\r\n"
            "END:VEVENT\r\n"
            "END:VCALENDAR\r\n"
        )
        instants = eds_expand.expand(
            ics, utc_epoch(2026, 10, 31), utc_epoch(2026, 11, 3)
        )
        self.assertEqual(instants, [utc_epoch(2026, 11, 1, 6, 30)])

    def test_recurring_fallback_hour_skips_edt_only_window_in_eds(self):
        # Daily-by-3 series from 2026-02-16T01:00 America/New_York lands on 2026-11-01T01:00.
        # EDS places that instance at 06:00Z (EST), so [05:15Z, 05:45Z] finds no instance.
        ics = (
            "BEGIN:VCALENDAR\r\n"
            "VERSION:2.0\r\n"
            "BEGIN:VEVENT\r\n"
            "UID:fallback-series@example.com\r\n"
            "DTSTART;TZID=America/New_York:20260216T010000\r\n"
            "DURATION:PT120M\r\n"
            "RRULE:FREQ=DAILY;INTERVAL=3\r\n"
            "END:VEVENT\r\n"
            "END:VCALENDAR\r\n"
        )
        in_edt_only_window = eds_expand.expand(
            ics, utc_epoch(2026, 11, 1, 5, 15), utc_epoch(2026, 11, 1, 5, 45)
        )
        self.assertEqual(in_edt_only_window, [])

        around_transition = eds_expand.expand(
            ics, utc_epoch(2026, 10, 28), utc_epoch(2026, 11, 5)
        )
        self.assertEqual(
            around_transition,
            [
                utc_epoch(2026, 10, 29, 5, 0),
                utc_epoch(2026, 11, 1, 6, 0),
                utc_epoch(2026, 11, 4, 6, 0),
            ],
        )

    def test_custom_vtimezone_resolves_from_calendar_component(self):
        # Custom TZID not in libical's builtin table must resolve via embedded VTIMEZONE.
        ics = (
            "BEGIN:VCALENDAR\r\n"
            "VERSION:2.0\r\n"
            "BEGIN:VTIMEZONE\r\n"
            "TZID:/example.org/Custom_Plus02\r\n"
            "BEGIN:STANDARD\r\n"
            "DTSTART:19700101T000000\r\n"
            "TZOFFSETFROM:+0200\r\n"
            "TZOFFSETTO:+0200\r\n"
            "END:STANDARD\r\n"
            "END:VTIMEZONE\r\n"
            "BEGIN:VEVENT\r\n"
            "UID:custom-tz@example.com\r\n"
            "DTSTART;TZID=/example.org/Custom_Plus02:20260610T100000\r\n"
            "DURATION:PT1H\r\n"
            "RRULE:FREQ=DAILY;COUNT=2\r\n"
            "END:VEVENT\r\n"
            "END:VCALENDAR\r\n"
        )
        instants = eds_expand.expand(
            ics, utc_epoch(2026, 6, 9), utc_epoch(2026, 6, 15)
        )
        self.assertEqual(
            instants,
            [utc_epoch(2026, 6, 10, 8, 0), utc_epoch(2026, 6, 11, 8, 0)],
        )

    def test_exdate_omits_excluded_occurrence(self):
        ics = (
            "BEGIN:VCALENDAR\r\n"
            "VERSION:2.0\r\n"
            "BEGIN:VEVENT\r\n"
            "UID:exdate@example.com\r\n"
            "DTSTART:20260610T100000Z\r\n"
            "DURATION:PT1H\r\n"
            "RRULE:FREQ=DAILY;COUNT=3\r\n"
            "EXDATE:20260611T100000Z\r\n"
            "END:VEVENT\r\n"
            "END:VCALENDAR\r\n"
        )
        instants = eds_expand.expand(
            ics, utc_epoch(2026, 6, 9), utc_epoch(2026, 6, 15)
        )
        self.assertEqual(
            instants,
            [utc_epoch(2026, 6, 10, 10, 0), utc_epoch(2026, 6, 12, 10, 0)],
        )

    def test_cli_returns_zero_on_match_and_one_on_mismatch(self):
        ics = (
            "BEGIN:VCALENDAR\r\n"
            "VERSION:2.0\r\n"
            "BEGIN:VEVENT\r\n"
            "UID:cli@example.com\r\n"
            "DTSTART:20260610T100000Z\r\n"
            "DURATION:PT1H\r\n"
            "END:VEVENT\r\n"
            "END:VCALENDAR\r\n"
        )
        with tempfile.TemporaryDirectory() as tmp:
            dump = pathlib.Path(tmp)
            (dump / "case1.orig.ics").write_text(ics)
            (dump / "case1.ours.ics").write_text(ics)
            case = {
                "uid": "cli@example.com",
                "from": utc_epoch(2026, 6, 9),
                "until": utc_epoch(2026, 6, 12),
                "theirs_orig": [utc_epoch(2026, 6, 10, 10, 0)],
            }
            (dump / "case1.json").write_text(json.dumps(case))

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = eds_expand.run(dump)
            self.assertEqual(rc, 0)
            self.assertEqual(out.getvalue().strip(), "1 cases, 0 differ")

            case["theirs_orig"] = [utc_epoch(2026, 6, 10, 11, 0)]
            (dump / "case1.json").write_text(json.dumps(case))
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = eds_expand.run(dump)
            self.assertEqual(rc, 1)
            lines = out.getvalue().strip().splitlines()
            self.assertEqual(len(lines), 2)
            self.assertTrue(lines[0].startswith("case1\teds(ours) 1\tical-rs(orig) 1"))
            self.assertEqual(lines[1], "1 cases, 1 differ")


if __name__ == "__main__":
    unittest.main()
