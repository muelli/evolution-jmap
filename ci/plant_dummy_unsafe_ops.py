#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# `ci/unsafe-ops-report.sh` runs this on a scratch copy of `rust/`, never on
# the real source.
#
# Clippy's `multiple_unsafe_ops_per_block` lists the operations of a block
# only when it holds more than one. A block with its one documented
# operation, the project's own style, stays silent. This script inserts one
# harmless, known operation as the first statement of every `unsafe { ... }`
# block, so every block reports its real operations plus this one. The
# report step then subtracts it. This is the method of item 238(d).
#
# A plain scan, not a parser: it tracks comments and string and byte-string
# literals only so that the text "unsafe {" inside one of those does not
# count. A character literal cannot hold that text, so this script does not
# track those.
import re
import sys
from pathlib import Path

DUMMY = 'let _ = ::std::str::from_utf8_unchecked(b""); '

UNSAFE_BLOCK = re.compile(r"\bunsafe\s*\{")
RAW_STRING_START = re.compile(r'b?r(#*)"')
STRING = re.compile(r'"(?:\\.|[^"\\])*"', re.S)


def find_block_comment_end(src, i):
    depth = 1
    j = i + 2
    n = len(src)
    while j < n and depth > 0:
        if src[j : j + 2] == "/*":
            depth += 1
            j += 2
        elif src[j : j + 2] == "*/":
            depth -= 1
            j += 2
        else:
            j += 1
    return j


def find_raw_string_end(src, match):
    hashes = match.group(1)
    closer = '"' + hashes
    k = src.find(closer, match.end())
    return len(src) if k == -1 else k + len(closer)


def plant(src):
    out = []
    i = 0
    n = len(src)
    while i < n:
        if src[i : i + 2] == "/*":
            j = find_block_comment_end(src, i)
            out.append(src[i:j])
            i = j
            continue
        if src[i : i + 2] == "//":
            j = src.find("\n", i)
            j = n if j == -1 else j
            out.append(src[i:j])
            i = j
            continue
        m = RAW_STRING_START.match(src, i)
        if m:
            j = find_raw_string_end(src, m)
            out.append(src[i:j])
            i = j
            continue
        if src[i] == '"':
            m = STRING.match(src, i)
            if m:
                out.append(m.group(0))
                i = m.end()
                continue
        m = UNSAFE_BLOCK.match(src, i)
        if m:
            out.append(m.group(0))
            # A safety comment can open the block instead of preceding it
            # (`unsafe { // SAFETY: ... }`). Clippy ties that comment to
            # whatever comes first in the block, so skip past any leading
            # comment lines before inserting the dummy operation.
            j = m.end()
            while True:
                k = j
                while k < n and src[k] in " \t\r\n":
                    k += 1
                if src[k : k + 2] == "//":
                    nl = src.find("\n", k)
                    j = n if nl == -1 else nl + 1
                elif src[k : k + 2] == "/*":
                    j = find_block_comment_end(src, k)
                else:
                    j = k
                    break
            out.append(src[m.end() : j])
            out.append(DUMMY)
            i = j
            continue
        out.append(src[i])
        i += 1
    return "".join(out)


def main():
    if len(sys.argv) != 2:
        print(f"usage: {sys.argv[0]} <scratch-rust-root>", file=sys.stderr)
        return 2
    root = Path(sys.argv[1])
    planted = 0
    for path in sorted(root.glob("crates/*/**/*.rs")):
        src = path.read_text(encoding="utf-8")
        out = plant(src)
        if out != src:
            path.write_text(out, encoding="utf-8")
            planted += out.count(DUMMY)
    print(f"planted {planted} dummy operations", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
