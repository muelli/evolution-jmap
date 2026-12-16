# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the dummy-operation planter.

Run: python3 -m unittest discover -s ci -p 'test_*.py'
"""

import unittest

from plant_dummy_unsafe_ops import DUMMY, plant


class Plant(unittest.TestCase):
    def test_a_plain_block_gets_the_dummy_right_after_the_brace(self):
        out = plant("fn f() { unsafe { ptr.read() } }")
        self.assertEqual(out, f"fn f() {{ unsafe {{ {DUMMY}ptr.read() }} }}")

    def test_the_dummy_comes_after_a_leading_safety_comment(self):
        src = "unsafe {\n    // SAFETY: fine\n    ptr.read()\n}"
        out = plant(src)
        self.assertEqual(
            out, f"unsafe {{\n    // SAFETY: fine\n    {DUMMY}ptr.read()\n}}"
        )

    def test_the_dummy_comes_after_several_leading_comment_lines(self):
        src = "unsafe {\n    // one\n    // two\n    ptr.read()\n}"
        out = plant(src)
        self.assertEqual(
            out, f"unsafe {{\n    // one\n    // two\n    {DUMMY}ptr.read()\n}}"
        )

    def test_a_leading_block_comment_also_keeps_its_place(self):
        src = "unsafe { /* SAFETY: fine */ ptr.read() }"
        out = plant(src)
        self.assertEqual(out, f"unsafe {{ /* SAFETY: fine */ {DUMMY}ptr.read() }}")

    def test_unsafe_fn_is_not_a_block_and_is_untouched(self):
        src = "unsafe fn f() { ptr.read() }"
        self.assertEqual(plant(src), src)

    def test_unsafe_extern_is_not_a_block_and_is_untouched(self):
        src = 'unsafe extern "C" { fn f(); }'
        self.assertEqual(plant(src), src)

    def test_unsafe_impl_is_not_a_block_and_is_untouched(self):
        src = "unsafe impl Send for T {}"
        self.assertEqual(plant(src), src)

    def test_the_text_unsafe_brace_inside_a_line_comment_is_untouched(self):
        src = "// see unsafe { ... } above\nfn f() {}"
        self.assertEqual(plant(src), src)

    def test_the_text_unsafe_brace_inside_a_string_is_untouched(self):
        src = 'let s = "unsafe { oops }";'
        self.assertEqual(plant(src), src)

    def test_the_text_unsafe_brace_inside_a_raw_string_is_untouched(self):
        src = 'let s = r"unsafe { oops }";'
        self.assertEqual(plant(src), src)

    def test_the_text_unsafe_brace_inside_a_hashed_raw_string_is_untouched(self):
        src = 'let s = r#"unsafe { "oops" }"#;'
        self.assertEqual(plant(src), src)

    def test_an_empty_block_still_gets_the_dummy(self):
        out = plant("unsafe {}")
        self.assertEqual(out, f"unsafe {{{DUMMY}}}")

    def test_two_blocks_each_get_their_own_dummy(self):
        out = plant("unsafe { a() } unsafe { b() }")
        self.assertEqual(out, f"unsafe {{ {DUMMY}a() }} unsafe {{ {DUMMY}b() }}")


if __name__ == "__main__":
    unittest.main()
