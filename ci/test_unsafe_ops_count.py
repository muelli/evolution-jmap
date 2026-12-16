# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the unsafe-operation counter.

Run: python3 -m unittest discover -s ci -p 'test_*.py'
"""

import json
import tempfile
import unittest
from pathlib import Path

from unsafe_ops_count import GENERATED, classify, crate_of, drop_one_dummy, read_blocks


class Classify(unittest.TestCase):
    def test_a_g_prefixed_call_is_an_ffi_call(self):
        self.assertEqual(classify("function call", "g_object_ref(obj)"), "ffi call")

    def test_a_sys_module_call_is_an_ffi_call(self):
        self.assertEqual(classify("function call", "glib_sys::g_free(p)"), "ffi call")

    def test_a_plain_rust_call_is_a_rust_unsafe_fn_call(self):
        self.assertEqual(
            classify("function call", "std::str::from_utf8_unchecked(b)"),
            "rust unsafe fn call",
        )

    def test_a_method_call_is_an_unsafe_method_call(self):
        self.assertEqual(classify("method call", "ptr.read()"), "unsafe method call")

    def test_an_unrecognised_kind_passes_through(self):
        self.assertEqual(classify("raw pointer dereference", "*p"), "raw pointer dereference")


class CrateOf(unittest.TestCase):
    def test_a_src_file_names_its_crate_and_part(self):
        self.assertEqual(
            crate_of("/repo/rust/crates/jmap-ui/src/link.rs"), ("jmap-ui", "src")
        )

    def test_a_tests_file_names_its_crate_and_part(self):
        self.assertEqual(
            crate_of("/repo/rust/crates/jmap-ui/tests/connect.rs"), ("jmap-ui", "tests")
        )

    def test_a_build_script_has_no_part_but_keeps_its_crate(self):
        self.assertEqual(crate_of("/repo/rust/crates/eds-sys/build.rs")[0], "eds-sys")

    def test_a_generated_bindgen_file_is_not_attributed_to_the_crate(self):
        crate, _part = crate_of(
            "/repo/rust/target/debug/build/eds-sys-abc/out/bindings.rs"
        )
        self.assertEqual(crate, GENERATED)

    def test_an_unrecognised_path_is_a_question_mark(self):
        self.assertEqual(crate_of("/repo/rust/src/main.rs"), ("?", "?"))


class DropOneDummy(unittest.TestCase):
    def test_the_dummy_operation_is_removed(self):
        ops = [
            ("rust unsafe fn call", 'from_utf8_unchecked(b"")'),
            ("ffi call", "g_free(p)"),
        ]
        self.assertEqual(drop_one_dummy(ops, "src/f.rs"), [("ffi call", "g_free(p)")])

    def test_only_one_dummy_is_removed_if_two_look_alike(self):
        op = ("rust unsafe fn call", 'from_utf8_unchecked(b"")')
        self.assertEqual(drop_one_dummy([op, op], "src/f.rs"), [op])

    def test_a_block_with_no_dummy_is_returned_unchanged(self):
        ops = [("ffi call", "g_free(p)")]
        self.assertEqual(drop_one_dummy(ops, "src/f.rs"), ops)


def clippy_message(code, file_name, line, col, children=()):
    return json.dumps(
        {
            "reason": "compiler-message",
            "message": {
                "code": {"code": code},
                "spans": [
                    {
                        "file_name": file_name,
                        "line_start": line,
                        "column_start": col,
                        "is_primary": True,
                    }
                ],
                "children": [
                    {
                        "message": f"{kind} occurs here",
                        "spans": [
                            {
                                "line_start": 1,
                                "line_end": 1,
                                "text": [{"text": text, "highlight_start": 1, "highlight_end": len(text) + 1}],
                            }
                        ],
                    }
                    for kind, text in children
                ],
            },
        }
    )


class ReadBlocks(unittest.TestCase):
    def test_a_multi_op_block_lists_its_operations(self):
        lines = [
            clippy_message(
                "clippy::multiple_unsafe_ops_per_block",
                "src/f.rs",
                10,
                5,
                children=[("function call", "g_free(p)"), ("method call", "p.read()")],
            )
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "clippy.json"
            path.write_text("\n".join(lines), encoding="utf-8")
            blocks, undocumented = read_blocks(str(path))
        self.assertEqual(len(blocks), 1)
        self.assertEqual(undocumented, set())
        ((_key, ops),) = blocks.items()
        self.assertEqual([kind for kind, _text in ops], ["ffi call", "unsafe method call"])

    def test_an_undocumented_block_is_recorded_separately(self):
        lines = [
            clippy_message("clippy::undocumented_unsafe_blocks", "src/f.rs", 20, 1),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "clippy.json"
            path.write_text("\n".join(lines), encoding="utf-8")
            blocks, undocumented = read_blocks(str(path))
        self.assertEqual(blocks, {})
        self.assertEqual(undocumented, {("src/f.rs", 20, 1)})

    def test_an_unrelated_lint_code_is_ignored(self):
        lines = [clippy_message("clippy::needless_return", "src/f.rs", 1, 1)]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "clippy.json"
            path.write_text("\n".join(lines), encoding="utf-8")
            blocks, undocumented = read_blocks(str(path))
        self.assertEqual(blocks, {})
        self.assertEqual(undocumented, set())


if __name__ == "__main__":
    unittest.main()
