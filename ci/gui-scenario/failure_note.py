# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Print a GitHub error annotation for a failed GUI scenario.

The annotations API is public, but the artifact and the job log are not.
The annotation thus shows which scenario failed and why.

Usage: failure_note.py <scenario> <artifact directory of the scenario>
"""

import os
import re
import sys

_STAMP = re.compile(r"^\[[^\]]*\] ")
# evolution.gdb writes this line before the backtrace of a fatal signal.
_CRASH_MARK = "===EVOLUTION-CRASH-BACKTRACE==="
# evolution.gdb writes this line before the top frames of the signalled thread.
_THREAD_MARK = "===EVOLUTION-CRASH-THREAD==="
# After the backtrace, evolution.gdb writes the crashed thread again with debug info.
_SYMBOLS_MARK = "===EVOLUTION-CRASH-SYMBOLS==="
_SIGNAL = re.compile(r" received signal (SIG\w+)")
_GLIB_MESSAGE = re.compile(r"\S+-(?:CRITICAL|ERROR) \*\*: (?:[0-9:.]+: )?(.*)")
# A gdb frame: "#0  0x7f.. in name (args) from /lib/x.so" or "at file.c:12".
_FRAME = re.compile(r"^(?:#\d+\s+)?(?:(0x[0-9a-f]+) in )?(\S+) \(.*?\)(?: from (\S+))?")
_MAX_FRAMES = 6


def _transcript_reason(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = [line.rstrip("\r\n") for line in f]
    for line in reversed(lines):
        text = _STAMP.sub("", line, count=1)
        if text.startswith("FAIL: "):
            return text[len("FAIL: "):]
    starts = [i for i, line in enumerate(lines) if line.startswith("Traceback ")]
    if starts:
        # The text of an exception can have more than one line. It starts at
        # the first line after the frames, which have an indent.
        text = [line for line in lines[starts[-1] + 1 :] if line.strip()]
        while len(text) > 1 and text[0].startswith(" "):
            del text[0]
        return " ".join(line.strip() for line in text) or None
    return None


def _frame(line):
    """Return a short name of one gdb frame line, or None."""
    m = _FRAME.match(line)
    if m is None:
        return None
    address, name, library = m.groups()
    if name == "??":
        # The address lets objdump of the library find the function.
        name = address or name
    if library:
        name += f" ({os.path.basename(library)})"
    return name


def _crash(path):
    """Return a summary of the crash in an evolution.log, or None."""
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = [line.rstrip("\r\n") for line in f]
    except OSError:
        return None
    try:
        end = lines.index(_CRASH_MARK)
    except ValueError:
        return None
    signal = None
    stop = end
    for i, line in enumerate(lines[:end]):
        m = _SIGNAL.search(line)
        if m:
            signal, stop = m.group(1), i
    # Keep the last GLib critical or error message before the signal.
    message = None
    for line in lines[:stop]:
        m = _GLIB_MESSAGE.search(line)
        if m:
            message = m.group(1)
    frames = []
    top = None
    if _SYMBOLS_MARK in lines[end:]:
        top = lines[lines.index(_SYMBOLS_MARK, end) + 1 :]
    elif _THREAD_MARK in lines[stop:end]:
        top = lines[lines.index(_THREAD_MARK, stop) + 1 : end]
    if top is not None:
        for line in top:
            if line.startswith("#"):
                frame = _frame(line)
                if frame:
                    frames.append(frame)
    elif stop + 1 < end:
        # An older evolution.gdb wrote only the frame where the thread stopped.
        frame = _frame(lines[stop + 1])
        if frame:
            frames.append(frame)
    text = "Evolution crashed"
    if signal:
        text += f": {signal}"
    if frames:
        text += " in " + " < ".join(frames[:_MAX_FRAMES])
    if message:
        text += f"; last GLib critical: {message}"
    return text + "; backtrace in evolution.log"


def reason(out):
    """Return the failure text of the transcripts below `out`."""
    found = []
    for root, dirs, files in os.walk(out):
        dirs.sort()
        if "transcript.txt" not in files:
            continue
        text = _transcript_reason(os.path.join(root, "transcript.txt"))
        if text is None:
            continue
        crash = _crash(os.path.join(root, "evolution.log"))
        if crash:
            text += f" ({crash})"
        instance = os.path.relpath(root, out)
        found.append(text if instance == "." else f"{instance}: {text}")
    if found:
        return "; ".join(found)
    return "no transcript"


def _escape_data(text):
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def annotation(scenario, text):
    """Return the workflow command for one failed scenario."""
    title = _escape_data(f"GUI scenario {scenario} failed")
    title = title.replace(":", "%3A").replace(",", "%2C")
    return f"::error title={title}::{_escape_data(text)}"


if __name__ == "__main__":
    print(annotation(sys.argv[1], reason(sys.argv[2])))
