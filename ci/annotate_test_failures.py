#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Print the failed tests of a `cargo test` or `ctest` log as GitHub error annotations.

A job log needs a sign-in, but the annotations of a job are public. With this
script, a reader with no sign-in sees why a test failed in a scheduled run.

Usage: annotate_test_failures.py LOG
"""

import re
import sys
from dataclasses import dataclass
from typing import Optional

# GitHub shows at most 10 error annotations for one step.
MAX_COMMANDS = 10
MAX_TEXT = 3000
TAIL_LINES = 30

_HEADER = re.compile(r"^---- (.+) stdout ----$")
_PANIC = re.compile(r"panicked at ([^\s:]+):(\d+):\d+:$")
_CTEST = re.compile(r"^\s+\d+ - (\S+ \(.+\))$")


@dataclass
class Failure:
    name: str
    text: str
    file: Optional[str] = None
    line: Optional[int] = None


def _failure(name, lines):
    file = line = None
    for index, text in enumerate(lines):
        panic = _PANIC.search(text)
        if panic:
            lines = lines[index:]
            file, line = panic.group(1), int(panic.group(2))
            # cargo prints a path relative to the workspace, which is rust/.
            if file.startswith("crates/"):
                file = "rust/" + file
            elif file.startswith("/"):
                file = line = None
            break
    lines = [text for text in lines if not text.startswith("note: run with `RUST_BACKTRACE")]
    return Failure(name, "\n".join(lines).strip(), file, line)


def failures(log):
    """The failed tests of the log, each one time, in the order of the log."""
    found = {}
    name, lines = None, []
    for text in log.splitlines() + ["failures:"]:
        header = _HEADER.match(text)
        if header or text == "failures:" or text.startswith("test result:"):
            if name is not None and name not in found:
                found[name] = _failure(name, lines)
            name, lines = (header.group(1) if header else None), []
        elif name is not None:
            lines.append(text)
    return list(found.values())


def failed_ctest_tests(log):
    """The entries of the list that ctest prints after "The following tests FAILED:"."""
    lines = log.splitlines()
    for index in range(len(lines) - 1, -1, -1):
        if lines[index].startswith("The following tests FAILED:"):
            found = []
            for text in lines[index + 1 :]:
                entry = _CTEST.match(text)
                if not entry:
                    break
                found.append(entry.group(1))
            return found
    return []


def _escape(text, in_property=False):
    text = text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
    if in_property:
        text = text.replace(":", "%3A").replace(",", "%2C")
    return text


def _command(title, text, file=None, line=None):
    if len(text) > MAX_TEXT:
        text = text[:MAX_TEXT] + "\n[cut]"
    properties = []
    if file:
        properties.append(f"file={_escape(file, True)}")
        properties.append(f"line={line}")
    properties.append(f"title={_escape(title, True)}")
    return f"::error {','.join(properties)}::{_escape(text)}"


def commands(log):
    """The workflow commands for the log, at most MAX_COMMANDS."""
    found = failures(log)
    ctest = failed_ctest_tests(log)
    if not found and not ctest:
        tail = "\n".join(log.splitlines()[-TAIL_LINES:])
        return [_command("No failed test found. End of the log", tail)]
    summary = []
    if ctest:
        summary.append("\n".join(ctest))
    room = MAX_COMMANDS - 1 if ctest else MAX_COMMANDS
    if len(found) > room:
        room = MAX_COMMANDS - 1
        left = found[room:]
        summary.append(f"{len(left)} more failed tests: " + ", ".join(f.name for f in left))
    out = [_command(f.name, f.text or "(no output)", f.file, f.line) for f in found[:room]]
    if summary:
        title = "Failed CTest tests" if ctest else "More failed tests"
        out.append(_command(title, "\n".join(summary)))
    return out


def main(argv):
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    with open(argv[1], encoding="utf-8", errors="replace") as log:
        for command in commands(log.read()):
            print(command)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
