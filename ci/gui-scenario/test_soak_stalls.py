# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of soak_stalls.py: the stall reports of the watchdog and the planned stops.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import unittest

import soak_stalls

# A report of the soak run on 2026-12-03, after a SIGSTOP of 150 s of Evolution.
STOPPED = (
    b"2026-12-03T19:01:56.362970Z  WARN jmap_backend_core::stall: main loop blocked for at least 150039 ms;"
    b" stack of the blocked thread:\n"
    b"  0x7f00 handler\n"
    b"  0x7f01 libc\n"
    b"  0x7f02 jmap_mail::store::folders\n"
)
STOP_RECORDS = [
    {"kind": "drop", "event": "begin", "time": "2026-12-03T18:24:26Z"},
    {"kind": "drop", "event": "end", "time": "2026-12-03T18:25:56Z"},
    {"kind": "stop", "event": "begin", "time": "2026-12-03T18:59:26Z"},
    {"kind": "stop", "event": "end", "time": "2026-12-03T19:01:56Z"},
]


def report(time, ms, frame=b"jmap_mail::store::folders"):
    return (
        time + b"  WARN jmap_backend_core::stall: main loop blocked for at least " + ms
        + b" ms; stack of the blocked thread:\n  0x1 handler\n  0x2 libc\n  0x3 " + frame + b"\n"
    )


class StallsTest(unittest.TestCase):
    def test_a_report_gives_its_length_kind_frames_and_time(self):
        (stall,) = soak_stalls.stalls(STOPPED)
        self.assertEqual(stall.ms, 150039)
        self.assertEqual(stall.kind, "ours")
        self.assertEqual(stall.frames, ["0x7f02 jmap_mail::store::folders"])
        self.assertAlmostEqual(stall.at % 60, 56.36297, places=4)

    def test_a_stall_in_other_code_and_one_with_no_stack(self):
        data = report(b"2026-12-03T10:00:00.0Z", b"1500", b"gtk_widget_show") + (
            b"2026-12-03T10:00:05.0Z  WARN jmap_backend_core::stall: main loop blocked for at least 300 ms;"
            b" stack of the blocked thread:\n  \n"
        )
        self.assertEqual([stall.kind for stall in soak_stalls.stalls(data)], ["other", "unknown"])

    def test_a_stall_with_major_page_faults_is_paging(self):
        # Soak run 4, 2026-12-22: the book factory waited for a page of its module at a timer.
        data = (
            b"2026-12-22T14:21:13.9Z  WARN jmap_backend_core::stall: main loop blocked for at least 1643 ms,"
            b" 2 major page faults; stack of the blocked thread:\n"
            b"  0x1 libebookbackendjmap.so+0x3e4409\n  0x2 libc.so.6+0x45cb0\n  0x3 libebookbackendjmap.so+0x3e0920\n"
        )
        (stall,) = soak_stalls.stalls(data)
        self.assertEqual((stall.ms, stall.kind, stall.faults), (1643, "paging", 2))
        self.assertEqual(stall.frames, ["0x3 libebookbackendjmap.so+0x3e0920"])

    def test_a_report_with_no_page_faults_keeps_its_kind(self):
        data = report(b"2026-12-22T14:21:13.9Z", b"1643").replace(b" ms;", b" ms, 0 major page faults;")
        (stall,) = soak_stalls.stalls(data)
        self.assertEqual((stall.ms, stall.kind, stall.faults), (1643, "ours", 0))

    def test_a_report_of_an_older_watchdog_has_no_fault_count(self):
        (stall,) = soak_stalls.stalls(report(b"2026-12-22T14:21:13.9Z", b"1643"))
        self.assertIsNone(stall.faults)

    def test_a_stall_with_no_stack_in_state_d_is_uninterruptible(self):
        data = (
            b"2026-12-24T00:26:59.0Z  WARN jmap_backend_core::stall: main loop blocked for at least 10600 ms,"
            b" 0 major page faults, thread state D (folio_wait_bit_common); stack of the blocked thread:\n  \n"
        )
        (stall,) = soak_stalls.stalls(data)
        self.assertEqual((stall.kind, stall.state, stall.wchan), ("uninterruptible", "D", "folio_wait_bit_common"))

    def test_a_stall_with_no_stack_in_another_state_stays_unknown(self):
        data = (
            b"2026-12-24T00:26:59.0Z  WARN jmap_backend_core::stall: main loop blocked for at least 4500 ms,"
            b" 0 major page faults, thread state S; stack of the blocked thread:\n  \n"
        )
        (stall,) = soak_stalls.stalls(data)
        self.assertEqual((stall.kind, stall.state, stall.wchan), ("unknown", "S", None))

    def test_a_late_stack_keeps_the_kind_of_its_frames(self):
        data = report(b"2026-12-24T00:26:59.0Z", b"4600").replace(
            b" ms;", b" ms, 0 major page faults, thread state D (io_schedule);")
        (stall,) = soak_stalls.stalls(data)
        self.assertEqual((stall.kind, stall.state), ("ours", "D"))

    def test_a_report_of_an_older_watchdog_has_no_state(self):
        (stall,) = soak_stalls.stalls(report(b"2026-12-22T14:21:13.9Z", b"1643"))
        self.assertIsNone(stall.state)

    def test_a_report_with_no_time_has_none(self):
        (stall,) = soak_stalls.stalls(report(b"", b"1500"))
        self.assertIsNone(stall.at)


class StopTest(unittest.TestCase):
    def test_only_stop_faults_give_windows(self):
        (window,) = soak_stalls.stop_windows(STOP_RECORDS)
        self.assertEqual(window[1] - window[0], 150 + 2 * soak_stalls.SLACK_S)

    def test_a_stall_of_a_planned_stop_is_stopped(self):
        found = soak_stalls.planned(soak_stalls.stalls(STOPPED), soak_stalls.stop_windows(STOP_RECORDS), 1000)
        self.assertEqual([stall.kind for stall in found], ["stopped"])

    def test_a_stall_that_goes_on_after_the_stop_keeps_its_kind_and_the_rest(self):
        data = report(b"2026-12-03T19:02:06.0Z", b"160000")
        (stall,) = soak_stalls.planned(soak_stalls.stalls(data), soak_stalls.stop_windows(STOP_RECORDS), 1000)
        self.assertEqual(stall.kind, "ours")
        self.assertEqual(stall.ms, 160000 - (150 + soak_stalls.SLACK_S) * 1000)

    def test_a_stall_outside_a_stop_and_one_with_no_time_stay_as_they_are(self):
        data = report(b"2026-12-03T18:25:00.0Z", b"5000") + report(b"", b"5000")
        found = soak_stalls.stalls(data)
        self.assertEqual(soak_stalls.planned(found, soak_stalls.stop_windows(STOP_RECORDS), 1000), found)

    def test_a_stop_with_no_end_lasts_to_the_end_of_the_run(self):
        records = STOP_RECORDS[:3]
        found = soak_stalls.planned(soak_stalls.stalls(STOPPED), soak_stalls.stop_windows(records), 1000)
        self.assertEqual([stall.kind for stall in found], ["stopped"])


if __name__ == "__main__":
    unittest.main()
