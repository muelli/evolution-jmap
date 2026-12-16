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


def _transcript_reason(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = [line.rstrip("\r\n") for line in f]
    for line in reversed(lines):
        text = _STAMP.sub("", line, count=1)
        if text.startswith("FAIL: "):
            return text[len("FAIL: "):]
    if any(line.startswith("Traceback ") for line in lines):
        for line in reversed(lines):
            if line.strip():
                return line.strip()
    return None


def _crashed(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return any(line.startswith(_CRASH_MARK) for line in f)
    except OSError:
        return False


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
        if _crashed(os.path.join(root, "evolution.log")):
            text += " (Evolution crashed: backtrace in evolution.log)"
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
