# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the suppression check.

Run: python3 -m unittest discover -s ci -p 'test_*.py'
"""

import io
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

from suppression_check import (
    check_each_run,
    check_format,
    check_versions,
    parse,
    unused_entries,
    used_patterns,
)

CI = Path(__file__).resolve().parent

SUPP = """\
# Header of the file. It has no entry.

# GLib: a race.
# not-fixed: glib 2.91.1
race_top:^g_once_impl$

# EDS: two entries with one reason.
# fixed-in: eds 3.60.0
race:^e_get_user_config_dir$
race:^e_server_side_source_init$
# fontconfig: a false positive.
# not-fixed: fontconfig 2.17.1
leak:FcPatternRemove
"""


def lookup_from(versions):
    return lambda library: versions.get(library)


def versions_errors(text, versions):
    return check_versions(parse(text, "test.supp"), lookup_from(versions))


class Parse(unittest.TestCase):
    def test_entries_with_one_reason_share_one_group(self):
        groups = parse(SUPP, "test.supp")
        self.assertEqual(
            [[e.pattern for e in g.entries] for g in groups],
            [
                ["^g_once_impl$"],
                ["^e_get_user_config_dir$", "^e_server_side_source_init$"],
                ["FcPatternRemove"],
            ],
        )

    def test_a_comment_right_after_an_entry_starts_a_new_group(self):
        groups = parse(SUPP, "test.supp")
        self.assertEqual(groups[2].tag.library, "fontconfig")

    def test_the_tag_gives_the_kind_library_and_version(self):
        tag = parse(SUPP, "test.supp")[1].tag
        self.assertEqual((tag.kind, tag.library, tag.version), ("fixed-in", "eds", "3.60.0"))


class Format(unittest.TestCase):
    def test_a_file_with_a_line_for_each_group_passes(self):
        self.assertEqual(check_format(parse(SUPP, "test.supp")), [])

    def test_an_entry_with_no_line_fails_and_names_the_entry(self):
        text = "# GLib: a race with no line.\nrace_top:^get_tmp_file$\n"
        errors = check_format(parse(text, "test.supp"))
        self.assertEqual(len(errors), 1)
        self.assertIn("test.supp:2", errors[0])
        self.assertIn("race_top:^get_tmp_file$", errors[0])

    def test_an_entry_with_no_comment_at_all_fails(self):
        self.assertEqual(len(check_format(parse("leak:foo\n", "test.supp"))), 1)

    def test_a_line_in_the_header_does_not_count_for_the_entry(self):
        text = "# not-fixed: glib 2.91.1\n\nrace_top:^g_once_impl$\n"
        self.assertEqual(len(check_format(parse(text, "test.supp"))), 1)

    def test_two_lines_for_one_group_fail(self):
        text = "# not-fixed: glib 2.91.1\n# fixed-in: glib 2.92\nrace_top:^x$\n"
        self.assertEqual(len(check_format(parse(text, "test.supp"))), 1)

    def test_an_unknown_library_fails(self):
        text = "# not-fixed: gtk 3.24.50\nrace_top:^x$\n"
        errors = check_format(parse(text, "test.supp"))
        self.assertEqual(len(errors), 1)
        self.assertIn("gtk", errors[0])

    def test_a_version_that_is_not_a_number_fails(self):
        text = "# not-fixed: glib master\nrace_top:^x$\n"
        self.assertEqual(len(check_format(parse(text, "test.supp"))), 1)

    def test_the_files_of_the_repository_pass(self):
        for name in ("lsan.supp", "tsan.supp"):
            path = CI / name
            with self.subTest(name=name):
                self.assertEqual(check_format(parse(path.read_text(), str(path))), [])


class Versions(unittest.TestCase):
    ALL_OLD = {"glib": "2.91.1", "eds": "3.56.2", "fontconfig": "2.17.1"}

    def test_the_checked_versions_and_an_older_one_than_the_fix_pass(self):
        self.assertEqual(versions_errors(SUPP, self.ALL_OLD), [])

    def test_a_library_with_the_fixed_version_fails_and_says_which_entry_to_remove(self):
        errors = versions_errors(SUPP, dict(self.ALL_OLD, eds="3.60.0"))
        self.assertEqual(len(errors), 1)
        self.assertIn("remove", errors[0])
        self.assertIn("race:^e_get_user_config_dir$", errors[0])
        self.assertIn("race:^e_server_side_source_init$", errors[0])

    def test_a_library_newer_than_the_fix_fails(self):
        self.assertEqual(len(versions_errors(SUPP, dict(self.ALL_OLD, eds="3.62.1"))), 1)

    def test_a_short_version_equals_its_long_form(self):
        text = "# fixed-in: fontconfig 2.19\nleak:FcPatternRemove\n"
        self.assertEqual(len(versions_errors(text, {"fontconfig": "2.19.0"})), 1)

    def test_a_newer_version_of_a_not_fixed_library_fails_and_asks_for_a_look(self):
        errors = versions_errors(SUPP, dict(self.ALL_OLD, glib="2.92.0"))
        self.assertEqual(len(errors), 1)
        self.assertIn("2.92.0", errors[0])
        self.assertIn("2.91.1", errors[0])
        self.assertIn("look at the entry again", errors[0])

    def test_an_older_version_of_a_not_fixed_library_also_fails(self):
        self.assertEqual(len(versions_errors(SUPP, dict(self.ALL_OLD, glib="2.88.0"))), 1)

    def test_a_library_that_is_not_found_fails(self):
        versions = dict(self.ALL_OLD)
        del versions["fontconfig"]
        errors = versions_errors(SUPP, versions)
        self.assertEqual(len(errors), 1)
        self.assertIn("fontconfig", errors[0])
        self.assertIn("not found", errors[0])

    def test_an_entry_with_no_line_fails_the_version_check_too(self):
        text = "# GLib: a race with no line.\nrace_top:^get_tmp_file$\n"
        self.assertEqual(len(versions_errors(text, self.ALL_OLD)), 1)

    def test_a_distribution_revision_is_not_part_of_the_upstream_version(self):
        self.assertEqual(versions_errors(SUPP, dict(self.ALL_OLD, fontconfig="2.17.1-3ubuntu1")), [])


TSAN_LOG = """\
running 3 tests
ThreadSanitizer: Matched 2 suppressions (pid=4242):
5 race_top:^g_once_impl$
1 race:^e_get_user_config_dir$
test result: ok
"""

LSAN_LOG = """\
-----------------------------------------------------
Suppressions used:
  count      bytes template
      2         48 FcPatternRemove
-----------------------------------------------------
"""


class Unused(unittest.TestCase):
    def test_the_matched_patterns_of_both_sanitizers_are_read(self):
        self.assertEqual(
            used_patterns(TSAN_LOG + LSAN_LOG),
            {
                ("race_top", "^g_once_impl$"),
                ("race", "^e_get_user_config_dir$"),
                ("leak", "FcPatternRemove"),
            },
        )

    def test_entries_that_matched_nothing_are_listed(self):
        unused = unused_entries(parse(SUPP, "test.supp"), TSAN_LOG)
        self.assertEqual(
            [str(e) for e in unused],
            ["race:^e_server_side_source_init$", "leak:FcPatternRemove"],
        )

    def test_a_log_with_all_entries_matched_lists_nothing(self):
        text = "# not-fixed: fontconfig 2.17.1\nleak:FcPatternRemove\n"
        self.assertEqual(unused_entries(parse(text, "test.supp"), LSAN_LOG), [])


class EachRun(unittest.TestCase):
    TEXT = "# not-fixed: fontconfig 2.17.1\n# each-run\nleak:FcPatternRemove\n"

    def test_an_entry_that_matched_passes(self):
        self.assertEqual(check_each_run(parse(self.TEXT, "test.supp"), LSAN_LOG), [])

    def test_an_entry_that_matched_nothing_fails_and_says_to_remove_it(self):
        errors = check_each_run(parse(self.TEXT, "test.supp"), TSAN_LOG)
        self.assertEqual(len(errors), 1)
        self.assertIn("test.supp:3: leak:FcPatternRemove", errors[0])
        self.assertIn("remove", errors[0])

    def test_an_entry_without_the_line_can_match_nothing(self):
        self.assertEqual(check_each_run(parse(SUPP, "test.supp"), "no reports\n"), [])

    def test_the_command_fails_for_an_entry_that_matched_nothing(self):
        from suppression_check import main

        with tempfile.TemporaryDirectory() as scratch:
            supp, log = Path(scratch) / "test.supp", Path(scratch) / "run.log"
            supp.write_text(self.TEXT)
            for text, status in ((LSAN_LOG, 0), (TSAN_LOG, 1)):
                log.write_text(text)
                with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                    self.assertEqual(main(["each-run", str(supp), str(log)]), status)


class CommandLine(unittest.TestCase):
    def test_the_unused_listing_never_fails(self):
        from suppression_check import main

        out = io.StringIO()
        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / "run.log"
            log.write_text("no reports at all\n")
            with redirect_stdout(out):
                status = main(["unused", str(CI / "tsan.supp"), str(log)])
        self.assertEqual(status, 0)
        self.assertIn("matched nothing", out.getvalue())


if __name__ == "__main__":
    unittest.main()
