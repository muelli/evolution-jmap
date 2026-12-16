#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Counts unsafe operations, not unsafe blocks, per crate. Reads clippy's
# JSON output for `multiple_unsafe_ops_per_block` and
# `undocumented_unsafe_blocks`. `ci/unsafe-ops-report.sh` produces that
# input and prints this script's table as a report-only step. The method
# matches item 238(d): a block merging two operations does not lower the
# count, so a refactor that only merges blocks shows no saving here.
#
# `--planted`: the input is from a scratch copy with one dummy operation
# planted into every block (`ci/plant_dummy_unsafe_ops.py`), so that a
# block of one real, documented operation, the project's own style, also
# shows up: the lint lists a block's operations only when it holds more
# than one. Drop the one dummy operation of each block before counting.
import collections
import json
import re
import sys

CRATE_PATTERN = re.compile(r"(?:.*/)?crates/([^/]+)/(src|tests|benches|examples)?")
C_PREFIX = re.compile(
    r"^(g|gtk|gdk|e|i_cal|icaltimezone|camel|pango|soup|secret|json|xml|sqlite3"
    r"|strlen|free|malloc|libc|gobject|gio|cairo|atk|webkit)_"
    r"|^(strlen|free|malloc|memcpy|strcmp|getenv|setenv)$"
)
DUMMY_TEXT = 'from_utf8_unchecked(b"")'


GENERATED = "(generated bindgen bindings)"


def crate_of(file_name):
    if "/target/" in file_name:
        # bindgen writes these to OUT_DIR at build time; nobody edits them
        # by hand, and the planter never sees them, so they carry no dummy.
        return (GENERATED, "?")
    m = CRATE_PATTERN.match(file_name)
    return (m.group(1), m.group(2) or "?") if m else ("?", "?")


def classify(kind, text):
    if "function call" in kind:
        callee = text.split("(")[0].split("::<")[0]
        last = callee.split("::")[-1].strip()
        if C_PREFIX.match(last) or re.search(r"(_sys|ffi|libc|sys)::", callee):
            return "ffi call"
        return "rust unsafe fn call"
    if "method call" in kind:
        return "unsafe method call"
    return kind


def op_text(span):
    chunk = span["text"][0] if span["text"] else None
    if chunk is None:
        return ""
    start, end = chunk["highlight_start"] - 1, chunk["highlight_end"] - 1
    if span["line_start"] == span["line_end"]:
        return chunk["text"][start:end]
    return chunk["text"][start:]


def read_blocks(path):
    blocks = {}
    undocumented = set()
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if message.get("reason") != "compiler-message":
                continue
            msg = message["message"]
            code = (msg.get("code") or {}).get("code")
            if code not in (
                "clippy::multiple_unsafe_ops_per_block",
                "clippy::undocumented_unsafe_blocks",
            ):
                continue
            primary = next(s for s in msg["spans"] if s["is_primary"])
            key = (primary["file_name"], primary["line_start"], primary["column_start"])
            if code == "clippy::undocumented_unsafe_blocks":
                undocumented.add(key)
                continue
            if key in blocks:
                continue
            ops = []
            for child in msg["children"]:
                kind = child["message"].replace(" occurs here", "")
                for span in child["spans"]:
                    ops.append((classify(kind, op_text(span)), op_text(span)))
            blocks[key] = ops
    return blocks, undocumented


def drop_one_dummy(ops, file_name):
    for i, (_kind, text) in enumerate(ops):
        if DUMMY_TEXT in text:
            return ops[:i] + ops[i + 1 :]
    if "/target/" not in file_name:
        print(f"WARN: a planted block has no dummy operation: {file_name}", file=sys.stderr)
    return ops


def main():
    args = [a for a in sys.argv[1:] if a != "--planted"]
    planted = "--planted" in sys.argv[1:]
    if len(args) != 1:
        print(f"usage: {sys.argv[0]} <clippy-json-file> [--planted]", file=sys.stderr)
        return 2
    blocks, undocumented = read_blocks(args[0])

    per_crate = collections.defaultdict(collections.Counter)
    for (file_name, _line, _col), ops in blocks.items():
        if planted:
            ops = drop_one_dummy(ops, file_name)
        crate, part = crate_of(file_name)
        counter = per_crate[crate]
        counter["blocks"] += 1
        counter["ops"] += len(ops)
        if len(ops) > 1:
            counter["multi"] += 1
        if part == "tests" or part == "benches":
            counter["test_ops"] += len(ops)
    for file_name, _line, _col in undocumented:
        crate, _part = crate_of(file_name)
        per_crate[crate]["undocumented"] += 1

    print("crate\tblocks\tops\tmulti-op blocks\tundocumented\tops in tests")
    total = collections.Counter()
    for crate, counts in sorted(per_crate.items(), key=lambda kv: -kv[1]["ops"]):
        print(
            f"{crate}\t{counts['blocks']}\t{counts['ops']}\t{counts['multi']}"
            f"\t{counts['undocumented']}\t{counts['test_ops']}"
        )
        total.update(counts)
    print(
        f"TOTAL\t{total['blocks']}\t{total['ops']}\t{total['multi']}"
        f"\t{total['undocumented']}\t{total['test_ops']}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
