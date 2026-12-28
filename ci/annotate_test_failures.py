#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Print the failed tests of a `cargo test` or `ctest` log as GitHub error annotations.

A job log needs a sign-in, but the annotations of a job are public. With this
script, a reader with no sign-in sees why a test failed in a scheduled run.

Usage: annotate_test_failures.py LOG
"""

import os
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
_RUNNING = re.compile(r"^\s+Running\s+.*\(([^)]+)\)\s*$")
_SECTION_START = re.compile(
    r"^(?:\s+Doc-tests\s+\S+|\s+Finished\s+|\s+Compiling\s+|\s*Start\s+\d+:|\s*\d+/\d+\s+Test\s+#\d+:)"
)
_CTEST_END = re.compile(
    r"^(?:\s*Start\s+\d+:|\s*\d+/\d+\s+Test\s+#\d+:|\d+% tests passed|The following tests FAILED:)"
)
_CTEST_EXCEPTION = re.compile(
    r"^\s*\d+/\d+\s+Test\s+#\d+:\s+(\S+)\s+\.+(.*?)\*\*\*Exception:\s*(.*?)\s+\d+\.\d+\s+sec\s*$"
)
_RERUN = re.compile(r"error: test failed, to rerun pass `([^`]+)`$")
_SIGNAL = re.compile(
    r"^\s*process didn't exit successfully: `([^`]+)` \((signal: [^)]+)\)\s*$"
)
_SIGNAL_NAME = re.compile(r"^signal:\s*(\d+)(?:,\s*([A-Z0-9_]+))?")
_CARGO_HASH = re.compile(r"-[0-9a-f]{16}(?:\.exe)?$")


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


def _binary_name(command, rerun, running_path):
    if running_path and (command == running_path or command.startswith(running_path + " ")):
        exe = running_path
    else:
        exe = command.split()[0] if command.strip() else command
    binary = _CARGO_HASH.sub("", os.path.basename(exe))
    if rerun:
        if rerun.startswith("-p "):
            return rerun[3:]
        if rerun == "--lib":
            return f"{binary} --lib" if binary else rerun
        if rerun.startswith("--test "):
            return rerun[len("--test ") :]
        if rerun.startswith("--bin "):
            return rerun[len("--bin ") :]
        return f"{binary} ({rerun})" if binary else rerun
    return binary


def _signal_label(signal_text):
    match = _SIGNAL_NAME.match(signal_text)
    if match and match.group(2):
        return match.group(2)
    if match:
        return f"signal {match.group(1)}"
    return signal_text


def _tail_within_budget(lines, budget):
    kept = [text for text in lines if not text.startswith("note: run with `RUST_BACKTRACE")]
    while kept and not kept[0].strip():
        kept.pop(0)
    while kept and not kept[-1].strip():
        kept.pop()
    tail = kept[-TAIL_LINES:]
    joined = "\n".join(tail)
    if len(joined) <= budget:
        return joined
    marker = "[cut]\n"
    if budget <= len(marker):
        return ""
    room = budget - len(marker)
    picked = []
    used = 0
    for text in reversed(tail):
        extra = len(text) + (1 if picked else 0)
        if used + extra > room:
            if not picked:
                picked.append(text[-room:])
            break
        picked.append(text)
        used += extra
    picked.reverse()
    return marker + "\n".join(picked)


def _abort_text(headline, lines):
    budget = MAX_TEXT - len(headline) - 1
    tail = _tail_within_budget(lines, budget) if budget > 20 else ""
    return f"{headline}\n{tail}" if tail else headline


def _cargo_signal_failure(command, signal, section_lines, running_path):
    lines = list(section_lines)
    while lines and not lines[-1].strip():
        lines.pop()
    if lines and lines[-1].strip() == "Caused by:":
        lines.pop()
        while lines and not lines[-1].strip():
            lines.pop()
    rerun = None
    if lines:
        rerun_match = _RERUN.search(lines[-1])
        if rerun_match:
            rerun = rerun_match.group(1)
            prefix = lines[-1][: rerun_match.start()].rstrip()
            if prefix:
                lines[-1] = prefix
            else:
                lines.pop()
    binary = _binary_name(command, rerun, running_path)
    label = _signal_label(signal)
    failure_name = f"{binary} ({label})" if binary else label
    headline = f"process didn't exit successfully: `{command}` ({signal})"
    return Failure(failure_name, _abort_text(headline, lines))


def failures(log):
    """The failed and signal-aborted tests of the log, each one time, in log order."""
    found = {}
    name, lines = None, []
    section_lines, running_path = [], None
    ctest_exc = None

    def record(failure):
        if failure.name not in found:
            found[failure.name] = failure
        if ctest_exc is not None:
            ctest_exc[3] = True

    def flush_ctest_exc():
        nonlocal ctest_exc
        if ctest_exc is not None and not ctest_exc[3]:
            ctest_name, reason, exc_lines, _ = ctest_exc
            record(Failure(f"{ctest_name} ({reason})", _abort_text(reason, exc_lines)))
        ctest_exc = None

    for text in log.splitlines() + ["failures:"]:
        if name is None and _CTEST_END.match(text):
            flush_ctest_exc()

        header = _HEADER.match(text)
        if header or text == "failures:" or text.startswith("test result:"):
            if name is not None:
                record(_failure(name, lines))
            name, lines = (header.group(1) if header else None), []
            if text.startswith("test result:"):
                section_lines, running_path = [], None
            continue

        if name is not None:
            lines.append(text)
            continue

        ctest_match = _CTEST_EXCEPTION.match(text)
        if ctest_match:
            reason = " ".join(part.strip() for part in ctest_match.group(2, 3) if part.strip()) or "Exception"
            ctest_exc = [ctest_match.group(1), reason, [], False]
            section_lines, running_path = [], None
            continue

        signal_match = _SIGNAL.match(text)
        if signal_match:
            record(
                _cargo_signal_failure(
                    signal_match.group(1),
                    signal_match.group(2),
                    section_lines,
                    running_path,
                )
            )
            section_lines, running_path = [], None
            continue

        running_match = _RUNNING.match(text)
        if running_match:
            section_lines, running_path = [], running_match.group(1)
            continue

        if _SECTION_START.match(text):
            section_lines, running_path = [], None
            continue

        section_lines.append(text)
        if ctest_exc is not None:
            ctest_exc[2].append(text)

    flush_ctest_exc()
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
