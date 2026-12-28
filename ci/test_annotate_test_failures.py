# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of annotate_test_failures.py: the failed tests of a log as annotations.

Run: python3 -m unittest discover -s ci -p 'test_*.py'
"""

import unittest

import annotate_test_failures as tfa

# The shape of a `ctest --output-on-failure` run of two `cargo test` binaries.
LOG = """\
test a_second_connect_uses_changes ... FAILED
test it_passes ... ok

failures:

---- a_second_connect_uses_changes stdout ----
2026-12-05T01:20:00Z DEBUG jmap_client: a line of the log, 100% of it

thread 'a_second_connect_uses_changes' (4242) panicked at crates/jmap-functional/tests/book-changes.rs:116:5:
assertion `left == right` failed: the first connect made a /changes call
  left: 1
 right: 0
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    a_second_connect_uses_changes

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.21s

---- store::a_hung_service stdout ----
no panic line here, only output
second line

failures:
    store::a_hung_service

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s

The following tests FAILED:
\t 12 - functional-book-changes (Failed)
\t 31 - functional-secret-store (Timeout)
Errors while running CTest
"""

# Real `cargo test --no-fail-fast` output captured from a workspace where three
# test binaries die from signals (SIGABRT, SIGSEGV, SIGTRAP), one fails with a
# panic, and a later crate and doc-tests pass.
CARGO_ABORT_LOG = """\
warning: function `stderr_raw` is never used
 --> crates/pkg_a/src/lib.rs:4:4
  |
4 | fn stderr_raw(msg: &str) {
  |    ^^^^^^^^^^

   Compiling pkg-a v0.1.0 (/tmp/real-abort-fixture/crates/pkg_a)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.94s
     Running unittests src/lib.rs (/tmp/real-abort-fixture/target/debug/deps/pkg_a-c962b2c640f7a679)

running 2 tests
(pkg_a:4242): GLib-GIO-ERROR **: 10:15:00.123: Settings schema 'org.gnome.evolution.mail' is not installed
error: test failed, to rerun pass `-p pkg-a --lib`

Caused by:
  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/pkg_a-c962b2c640f7a679` (signal: 6, SIGABRT: process abort signal)
     Running tests/marshal.rs (/tmp/real-abort-fixture/target/debug/deps/marshal-531f96f6daf4d100)

running 1 test
free(): invalid pointer
error: test failed, to rerun pass `-p pkg-a --test marshal`

Caused by:
  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/marshal-531f96f6daf4d100` (signal: 11, SIGSEGV: invalid memory reference)
     Running tests/normal_fail.rs (/tmp/real-abort-fixture/target/debug/deps/normal_fail-84eca2e4c927b249)

running 1 test
test panics_normally ... FAILED

failures:

---- panics_normally stdout ----

thread 'panics_normally' (296069) panicked at crates/pkg_a/tests/normal_fail.rs:3:5:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    panics_normally

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `-p pkg-a --test normal_fail`
     Running tests/sigtrap_suite.rs (/tmp/real-abort-fixture/target/debug/deps/sigtrap_suite-407f78a5dac70d46)

running 1 test
(jmap_ui-abc123:9999): GLib-GIO-ERROR **: 04:17:01.000: Settings schema 'org.gnome.evolution.mail' is not installed
error: test failed, to rerun pass `-p pkg-a --test sigtrap_suite`

Caused by:
  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/sigtrap_suite-407f78a5dac70d46` (signal: 5, SIGTRAP: trace/breakpoint trap)
     Running unittests src/lib.rs (/tmp/real-abort-fixture/target/debug/deps/pkg_b-935aeaa45fabe473)

running 1 test
test passes_in_pkg_b ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

   Doc-tests pkg_a

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: 4 targets failed:
    `-p pkg-a --lib`
    `-p pkg-a --test marshal`
    `-p pkg-a --test normal_fail`
    `-p pkg-a --test sigtrap_suite`
"""

# Real `cargo test -- --test-threads=1` output when a test aborts without
# printing a newline, so cargo writes its error on the same line.
SILENT_ABORT_LOG = """\
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.33s
     Running tests/silent_abort.rs (/tmp/real-abort-fixture/target/debug/deps/silent_abort-54d179345e921ac6)

running 1 test
test silent_abort_test ... error: test failed, to rerun pass `-p pkg-a --test silent_abort`

Caused by:
  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/silent_abort-54d179345e921ac6 --test-threads=1` (signal: 6, SIGABRT: process abort signal)
"""

# Real single-crate `cargo test --no-fail-fast` output (no `-p` in the rerun hint).
SINGLE_CRATE_ABORT_LOG = """\
    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.95s
     Running unittests src/lib.rs (/tmp/real-abort-fixture/target/debug/deps/abort_demo-3a4f26fefbbe4e27)

running 2 tests
test passes_in_lib ... ok
error: test failed, to rerun pass `--lib`

Caused by:
  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/abort_demo-3a4f26fefbbe4e27` (signal: 6, SIGABRT: process abort signal)
     Running tests/segfault_suite.rs (/tmp/real-abort-fixture/target/debug/deps/segfault_suite-d9eef43800f6ed0e)

running 1 test
error: test failed, to rerun pass `--test segfault_suite`

Caused by:
  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/segfault_suite-d9eef43800f6ed0e` (signal: 11, SIGSEGV: invalid memory reference)
"""

# Real `ctest --output-on-failure` output with direct CTest aborts and a
# cargo test binary that aborts with SIGABRT.
CTEST_ABORT_LOG = """\
Test project /tmp/real-abort-fixture/build
    Start 1: c-abort
1/3 Test #1: c-abort ..........................Subprocess aborted***Exception:   1.36 sec
assertion failed: ptr != NULL

    Start 2: c-segv
2/3 Test #2: c-segv ...........................***Exception: SegFault  1.33 sec
about to dereference NULL

    Start 3: rust-abort
3/3 Test #3: rust-abort .......................***Failed    1.60 sec
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.02s
     Running unittests src/lib.rs (/tmp/real-abort-fixture/target/debug/deps/pkg_a-c962b2c640f7a679)

running 2 tests
test aborts_with_glib_fatal ... (pkg_a:4242): GLib-GIO-ERROR **: 10:15:00.123: Settings schema 'org.gnome.evolution.mail' is not installed
error: test failed, to rerun pass `-p pkg-a --lib`

Caused by:
  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/pkg_a-c962b2c640f7a679 --test-threads=1` (signal: 6, SIGABRT: process abort signal)


0% tests passed, 3 tests failed out of 3

Total Test time (real) =   4.29 sec

The following tests FAILED:
\t  1 - c-abort (Subprocess aborted)
\t  2 - c-segv (SEGFAULT)
\t  3 - rust-abort (Failed)
Errors while running CTest
"""


class Failures(unittest.TestCase):
    def test_each_failed_test_gives_one_failure_with_its_panic(self):
        failures = tfa.failures(LOG)
        self.assertEqual(
            [f.name for f in failures],
            ["a_second_connect_uses_changes", "store::a_hung_service"],
        )
        first = failures[0]
        self.assertTrue(first.text.startswith("thread 'a_second_connect_uses_changes'"))
        self.assertIn("left: 1", first.text)
        self.assertNotIn("DEBUG", first.text)
        self.assertNotIn("RUST_BACKTRACE", first.text)
        self.assertNotIn("test result", first.text)

    def test_the_panic_location_is_a_path_of_the_repository(self):
        first = tfa.failures(LOG)[0]
        self.assertEqual(first.file, "rust/crates/jmap-functional/tests/book-changes.rs")
        self.assertEqual(first.line, 116)

    def test_a_failure_with_no_panic_line_keeps_its_output(self):
        second = tfa.failures(LOG)[1]
        self.assertEqual(second.text, "no panic line here, only output\nsecond line")
        self.assertIsNone(second.file)

    def test_the_same_test_is_reported_one_time(self):
        self.assertEqual(len(tfa.failures(LOG + LOG)), 2)

    def test_the_failed_ctest_names_are_found(self):
        self.assertEqual(
            tfa.failed_ctest_tests(LOG),
            ["functional-book-changes (Failed)", "functional-secret-store (Timeout)"],
        )


class Commands(unittest.TestCase):
    def test_a_failure_becomes_one_escaped_error_command(self):
        commands = tfa.commands(LOG)
        self.assertEqual(len(commands), 3)
        first = commands[0]
        self.assertEqual(len(first.splitlines()), 1)
        self.assertTrue(
            first.startswith(
                "::error file=rust/crates/jmap-functional/tests/book-changes.rs,line=116,"
                "title=a_second_connect_uses_changes::thread 'a_second_connect_uses_changes'"
            ),
            first,
        )
        self.assertIn("%0A  left: 1%0A", first)

    def test_a_title_has_no_separator_of_the_command(self):
        second = tfa.commands(LOG)[1]
        self.assertTrue(second.startswith("::error title=store%3A%3Aa_hung_service::"), second)

    def test_a_percent_sign_is_escaped(self):
        log = "---- t stdout ----\nthread 't' panicked at src/x.rs:1:1:\n50% done\n"
        self.assertIn("50%25 done", tfa.commands(log)[0])

    def test_the_last_command_lists_the_failed_ctest_tests(self):
        last = tfa.commands(LOG)[-1]
        self.assertTrue(last.startswith("::error title=Failed CTest tests::"), last)
        self.assertIn("functional-secret-store (Timeout)", last)

    def test_a_long_failure_is_cut(self):
        log = "---- t stdout ----\nthread 't' panicked at src/x.rs:1:1:\n" + "x" * 50000 + "\n"
        self.assertLessEqual(len(tfa.commands(log)[0]), tfa.MAX_TEXT + 200)

    def test_no_more_commands_than_one_step_can_show(self):
        log = "".join(f"---- t{i} stdout ----\nthread 't{i}' panicked at src/x.rs:1:1:\nno\n" for i in range(30))
        commands = tfa.commands(log)
        self.assertEqual(len(commands), tfa.MAX_COMMANDS)
        self.assertIn("21 more failed tests", commands[-1])

    def test_a_log_with_no_failed_test_gives_its_last_lines(self):
        log = "".join(f"line {i}\n" for i in range(100)) + "error[E0425]: cannot find function\n"
        commands = tfa.commands(log)
        self.assertEqual(len(commands), 1)
        self.assertTrue(commands[0].startswith("::error title=No failed test found. End of the log::"))
        self.assertIn("error[E0425]", commands[0])
        self.assertNotIn("line 10%0A", commands[0])


class AbortedTests(unittest.TestCase):
    def test_signal_aborted_binaries_are_reported_in_order(self):
        failures = tfa.failures(CARGO_ABORT_LOG)
        self.assertEqual(
            [f.name for f in failures],
            [
                "pkg-a --lib (SIGABRT)",
                "pkg-a --test marshal (SIGSEGV)",
                "panics_normally",
                "pkg-a --test sigtrap_suite (SIGTRAP)",
            ],
        )

        lib_abort = failures[0]
        self.assertIsNone(lib_abort.file)
        self.assertIsNone(lib_abort.line)
        self.assertIn("pkg_a-c962b2c640f7a679", lib_abort.text)
        self.assertIn("signal: 6, SIGABRT: process abort signal", lib_abort.text)
        self.assertIn("GLib-GIO-ERROR **:", lib_abort.text)
        self.assertNotIn("warning: function `stderr_raw`", lib_abort.text)

        segv = failures[1]
        self.assertIn("marshal-531f96f6daf4d100", segv.text)
        self.assertIn("signal: 11, SIGSEGV: invalid memory reference", segv.text)
        self.assertIn("free(): invalid pointer", segv.text)
        self.assertNotIn("GLib-GIO-ERROR", segv.text)

        normal = failures[2]
        self.assertEqual(normal.file, "rust/crates/pkg_a/tests/normal_fail.rs")
        self.assertEqual(normal.line, 3)

        sigtrap = failures[3]
        self.assertIn("sigtrap_suite-407f78a5dac70d46", sigtrap.text)
        self.assertIn("signal: 5, SIGTRAP: trace/breakpoint trap", sigtrap.text)
        self.assertIn("Settings schema 'org.gnome.evolution.mail' is not installed", sigtrap.text)

    def test_aborted_only_log_does_not_fall_back_to_end_of_log(self):
        # Drop the normal panic section; later targets still pass.
        log = "\n".join(
            [
                "     Running unittests src/lib.rs (/tmp/real-abort-fixture/target/debug/deps/pkg_a-c962b2c640f7a679)",
                "",
                "running 2 tests",
                "(pkg_a:4242): GLib-GIO-ERROR **: 10:15:00.123: Settings schema 'org.gnome.evolution.mail' is not installed",
                "error: test failed, to rerun pass `-p pkg-a --lib`",
                "",
                "Caused by:",
                "  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/pkg_a-c962b2c640f7a679` (signal: 6, SIGABRT: process abort signal)",
                "     Running unittests src/lib.rs (/tmp/real-abort-fixture/target/debug/deps/pkg_b-935aeaa45fabe473)",
                "",
                "running 1 test",
                "test passes_in_pkg_b ... ok",
                "",
                "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                "",
            ]
        )
        commands = tfa.commands(log)
        self.assertEqual(len(commands), 1)
        self.assertTrue(commands[0].startswith("::error title=pkg-a --lib (SIGABRT)::"), commands[0])
        self.assertIn("GLib-GIO-ERROR", commands[0])
        self.assertNotIn("No failed test found", commands[0])

    def test_silent_abort_on_same_line_keeps_test_name_and_rerun_target(self):
        failures = tfa.failures(SILENT_ABORT_LOG)
        self.assertEqual([f.name for f in failures], ["pkg-a --test silent_abort (SIGABRT)"])
        self.assertIn("signal: 6, SIGABRT: process abort signal", failures[0].text)
        self.assertIn("test silent_abort_test ...", failures[0].text)

    def test_single_crate_abort_names_binary_and_signal(self):
        failures = tfa.failures(SINGLE_CRATE_ABORT_LOG)
        self.assertEqual(
            [f.name for f in failures],
            ["abort_demo --lib (SIGABRT)", "segfault_suite (SIGSEGV)"],
        )
        self.assertIn("test passes_in_lib ... ok", failures[0].text)

    def test_aborted_binary_keeps_only_the_last_lines_before_the_signal(self):
        lines = [
            "   Compiling pkg-a v0.1.0 (/tmp/real-abort-fixture/crates/pkg_a)",
            "    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.27s",
            "     Running tests/many_lines.rs (/tmp/real-abort-fixture/target/debug/deps/many_lines-1b2cb5647abaca5b)",
            "",
            "running 1 test",
        ]
        lines.extend(f"stderr line {i}" for i in range(1, 51))
        lines.extend(
            [
                "error: test failed, to rerun pass `-p pkg-a --test many_lines`",
                "",
                "Caused by:",
                "  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/many_lines-1b2cb5647abaca5b` (signal: 6, SIGABRT: process abort signal)",
            ]
        )
        failures = tfa.failures("\n".join(lines))
        self.assertEqual([f.name for f in failures], ["pkg-a --test many_lines (SIGABRT)"])
        self.assertIn("stderr line 50", failures[0].text)
        self.assertIn("stderr line 21", failures[0].text)
        self.assertNotIn("stderr line 1\n", failures[0].text)
        self.assertNotIn("Compiling pkg-a", failures[0].text)

    def test_long_preceding_output_keeps_signal_and_last_crash_line(self):
        lines = [
            "     Running tests/noisy.rs (/tmp/real-abort-fixture/target/debug/deps/noisy-1b2cb5647abaca5b)",
            "",
            "running 1 test",
        ]
        lines.extend(f"noise {i}: " + ("x" * 400) for i in range(20))
        lines.extend(
            [
                "fatal: heap corruption right before abort",
                "error: test failed, to rerun pass `-p pkg-a --test noisy`",
                "",
                "Caused by:",
                "  process didn't exit successfully: `/tmp/real-abort-fixture/target/debug/deps/noisy-1b2cb5647abaca5b` (signal: 6, SIGABRT: process abort signal)",
            ]
        )
        commands = tfa.commands("\n".join(lines))
        self.assertEqual(len(commands), 1)
        self.assertIn("signal: 6, SIGABRT: process abort signal", commands[0])
        self.assertIn("fatal: heap corruption right before abort", commands[0])

    def test_ctest_signal_aborts_report_binary_signal_and_output(self):
        failures = tfa.failures(CTEST_ABORT_LOG)
        self.assertEqual(
            [f.name for f in failures],
            [
                "c-abort (Subprocess aborted)",
                "c-segv (SegFault)",
                "pkg-a --lib (SIGABRT)",
            ],
        )
        self.assertIn("assertion failed: ptr != NULL", failures[0].text)
        self.assertIn("about to dereference NULL", failures[1].text)
        self.assertIn("GLib-GIO-ERROR **:", failures[2].text)
        self.assertIn("signal: 6, SIGABRT: process abort signal", failures[2].text)

        commands = tfa.commands(CTEST_ABORT_LOG)
        self.assertEqual(len(commands), 4)
        self.assertTrue(commands[-1].startswith("::error title=Failed CTest tests::"), commands[-1])

    def test_signal_line_inside_captured_stdout_is_not_reported_twice(self):
        log = "\n".join(
            [
                "---- wrapper_test stdout ----",
                "child output:",
                "  process didn't exit successfully: `/tmp/child-1234567890abcdef` (signal: 6, SIGABRT: process abort signal)",
                "thread 'wrapper_test' panicked at crates/pkg_a/tests/wrap.rs:9:5:",
                "child aborted",
                "",
                "failures:",
                "    wrapper_test",
                "",
                "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s",
            ]
        )
        failures = tfa.failures(log)
        self.assertEqual([f.name for f in failures], ["wrapper_test"])

    def test_signal_without_name_or_rerun_uses_binary_and_signal_number(self):
        log = "\n".join(
            [
                "last line before kill",
                "Caused by:",
                "  process didn't exit successfully: `/tmp/target/debug/deps/marshal-531f96f6daf4d100` (signal: 99)",
            ]
        )
        failures = tfa.failures(log)
        self.assertEqual([f.name for f in failures], ["marshal (signal 99)"])
        self.assertIn("signal: 99", failures[0].text)
        self.assertIn("last line before kill", failures[0].text)

    def test_same_aborted_binary_is_reported_one_time(self):
        self.assertEqual(len(tfa.failures(CARGO_ABORT_LOG + CARGO_ABORT_LOG)), 4)


if __name__ == "__main__":
    unittest.main()
