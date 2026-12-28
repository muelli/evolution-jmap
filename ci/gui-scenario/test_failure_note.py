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

    def test_a_traceback_gives_all_lines_of_the_error_text(self):
        write(
            os.path.join(self.out, "transcript.txt"),
            "[13:01:30] wait\n"
            "Traceback (most recent call last):\n"
            '  File "x.py", line 1, in <module>\n'
            "gi.repository.GLib.GError: atspi_error: Method \"GetChildAtIndex\" doesn't exist\n"
            " (1)\n",
        )
        self.assertEqual(
            reason(self.out),
            "gi.repository.GLib.GError: atspi_error: "
            "Method \"GetChildAtIndex\" doesn't exist (1)",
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
            "timed out after 60s: x (Evolution crashed; backtrace in evolution.log)",
        )

    def test_a_crash_names_the_signal_and_the_top_frames(self):
        write(os.path.join(self.out, "transcript.txt"), "[1] FAIL: timed out after 60s: x\n")
        write(
            os.path.join(self.out, "evolution.log"),
            "[New Thread 0x7571827fc6c0 (LWP 2506)]\n"
            '\nThread 1 "evolution" received signal SIGSEGV, Segmentation fault.\n'
            "0x00007f00aa001a83 in ?? () from /usr/lib/evolution/libevolution-util.so.0\n"
            "\n===EVOLUTION-CRASH-THREAD===\n"
            "#0  0x00007f00aa001a83 in ?? () from /usr/lib/evolution/libevolution-util.so.0\n"
            "#1  0x00007f00aa0021c4 in ?? () from /usr/lib/evolution/libevolution-util.so.0\n"
            "#2  0x00007f00bb00f00d in g_closure_invoke () from /lib/libgobject-2.0.so.0\n"
            "#3  g_main_loop_run (loop=0x5) at ../glib/gmain.c:4590\n"
            "(More stack frames follow...)\n"
            "\n===EVOLUTION-CRASH-BACKTRACE===\n"
            "Thread 2 (Thread 0x2 (LWP 8)):\n"
            "#0  0x00007f00cc000001 in poll () from /lib/libc.so.6\n",
        )
        self.assertEqual(
            reason(self.out),
            "timed out after 60s: x (Evolution crashed: SIGSEGV in "
            "0x00007f00aa001a83 (libevolution-util.so.0) < "
            "0x00007f00aa0021c4 (libevolution-util.so.0) < "
            "g_closure_invoke (libgobject-2.0.so.0) < g_main_loop_run; "
            "backtrace in evolution.log)",
        )

    def test_a_crash_names_the_symbolised_frames_when_gdb_found_debug_info(self):
        write(os.path.join(self.out, "transcript.txt"), "[1] FAIL: x\n")
        write(
            os.path.join(self.out, "evolution.log"),
            'Thread 1 "evolution" received signal SIGSEGV, Segmentation fault.\n'
            "0x00007f00aa001a83 in ?? () from /usr/lib/evolution/libevolution-util.so.0\n"
            "===EVOLUTION-CRASH-THREAD===\n"
            "#0  0x00007f00aa001a83 in ?? () from /usr/lib/evolution/libevolution-util.so.0\n"
            "#1  0x00007f00bb00f00d in atk_object_ref_state_set () from /lib/libatk-1.0.so.0\n"
            "===EVOLUTION-CRASH-BACKTRACE===\n"
            "Thread 1 (Thread 0x1 (LWP 7)):\n"
            "#0  0x00007f00aa001a83 in ?? () from /usr/lib/evolution/libevolution-util.so.0\n"
            "===EVOLUTION-CRASH-SYMBOLS===\n"
            "gdb: debug info for /usr/lib/evolution/libevolution-util.so.0: /c/debuginfo\n"
            "From                To                  Syms Read   Shared Object Library\n"
            "0x00007f00aa000000  0x00007f00aa100000  Yes         /usr/lib/evolution/libevolution-util.so.0\n"
            "#0  ect_check (cell=0x0) at ../src/e-util/gal-a11y-e-cell-text.c:120\n"
            "#1  0x00007f00bb00f00d in atk_object_ref_state_set () from /lib/libatk-1.0.so.0\n",
        )
        self.assertEqual(
            reason(self.out),
            "x (Evolution crashed: SIGSEGV in ect_check < "
            "atk_object_ref_state_set (libatk-1.0.so.0); backtrace in evolution.log)",
        )

    def test_a_crash_names_the_last_glib_critical_before_the_signal(self):
        write(os.path.join(self.out, "transcript.txt"), "[1] FAIL: x\n")
        write(
            os.path.join(self.out, "evolution.log"),
            "(org.gnome.Evolution:73): Gtk-WARNING **: 03:52:10.001: not this one\n"
            "(org.gnome.Evolution:73): evolution-util-CRITICAL **: 03:52:12.851: "
            "tree_selection_model_select_single_row: assertion 'path != NULL' failed\n"
            '\nThread 1 "evolution" received signal SIGTRAP, Trace/breakpoint trap.\n'
            "0x00007571cb30b669 in ?? () from /usr/lib/x86_64-linux-gnu/libglib-2.0.so.0\n"
            "\n===EVOLUTION-CRASH-THREAD===\n"
            "#0  0x00007571cb30b669 in ?? () from /usr/lib/x86_64-linux-gnu/libglib-2.0.so.0\n"
            "\n===EVOLUTION-CRASH-BACKTRACE===\n",
        )
        self.assertEqual(
            reason(self.out),
            "x (Evolution crashed: SIGTRAP in 0x00007571cb30b669 (libglib-2.0.so.0); "
            "last GLib critical: tree_selection_model_select_single_row: "
            "assertion 'path != NULL' failed; backtrace in evolution.log)",
        )

    def test_a_crash_without_the_thread_mark_names_the_stop_frame(self):
        write(os.path.join(self.out, "transcript.txt"), "[1] FAIL: x\n")
        write(
            os.path.join(self.out, "evolution.log"),
            '\nThread 1 "evolution" received signal SIGABRT, Aborted.\n'
            "0x00007f0000000002 in __pthread_kill_implementation () from /lib/libc.so.6\n"
            "\n===EVOLUTION-CRASH-BACKTRACE===\n"
            "#0  0x00007f00cc000001 in poll () from /lib/libc.so.6\n",
        )
        self.assertEqual(
            reason(self.out),
            "x (Evolution crashed: SIGABRT in __pthread_kill_implementation (libc.so.6); "
            "backtrace in evolution.log)",
        )

    def test_a_crash_names_at_most_six_frames(self):
        frames = "".join(f"#{i}  0x0000000000000{i:03x} in f{i} () from /l.so\n" for i in range(9))
        write(os.path.join(self.out, "transcript.txt"), "[1] FAIL: x\n")
        write(
            os.path.join(self.out, "evolution.log"),
            'Thread 1 "evolution" received signal SIGSEGV, Segmentation fault.\n'
            "0x0000000000000000 in f0 () from /l.so\n"
            "===EVOLUTION-CRASH-THREAD===\n" + frames + "===EVOLUTION-CRASH-BACKTRACE===\n",
        )
        self.assertEqual(
            reason(self.out),
            "x (Evolution crashed: SIGSEGV in "
            + " < ".join(f"f{i} (l.so)" for i in range(6))
            + "; backtrace in evolution.log)",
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
