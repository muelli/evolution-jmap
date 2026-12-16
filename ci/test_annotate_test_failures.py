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


if __name__ == "__main__":
    unittest.main()
