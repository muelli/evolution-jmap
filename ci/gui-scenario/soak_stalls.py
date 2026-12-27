# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Read the stall reports of the main-loop watchdog, and mark the planned stops.

The watchdog (EVOLUTION_JMAP_STALL_MS) logs "main loop blocked for at least
N ms" with the stack of the blocked thread. The log line starts with its UTC
time. The kind of a stall is "paging" when the loop thread waited for a major
page fault in the stall, "ours" when a frame below the handler is in a jmap
module, and "other" for a stall in Evolution, GTK or another library. A stall
with no stack is "uninterruptible" when the thread was in state D (a wait that
a signal cannot break, often for the disk), else "unknown". A paging stall
comes from a host with too little free memory, not from a defect in the code.

A "stop" fault of the soak run stops the watchdog thread too. When the
process continues, the watchdog reports the full stop as a stall. planned()
gives such a stall the kind "stopped", so it does not fail the run.
"""

import collections
import datetime
import re

STALL = re.compile(
    rb"(?:(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z[^\n]*?)?"
    rb"main loop blocked for at least (\d+) ms(?:, (\d+) major page faults)?"
    rb"(?:, thread state (\S)(?: \(([^)\n]*)\))?)?;"
    rb" stack of the blocked thread:\n((?:[ \t]+0x.*\n)*)"
)
# A stall stack starts with the signal handler of the watchdog and the libc frame below it.
HANDLER_FRAMES = 2
OURS = re.compile(r"jmap", re.IGNORECASE)
# The fault log has whole seconds, and each record comes a moment after its signal.
SLACK_S = 2

# `at` is the time of the report in seconds since the epoch, or None. `faults`
# is the number of major page faults, or None from a watchdog that does not count them.
# `state` and `wchan` are the state of the thread in a stall where the handler did
# not run in time, from /proc, or None.
Stall = collections.namedtuple("Stall", "ms kind frames at faults state wchan", defaults=(None, None))


def _epoch(text):
    return datetime.datetime.fromisoformat(text + "+00:00").timestamp()


def stalls(data):
    """Return a list of Stall for the reports in `data`, a log with no colour codes."""
    found = []
    for time, ms, faults, state, wchan, stack in STALL.findall(data):
        frames = [line.strip() for line in stack.decode(errors="replace").splitlines()][HANDLER_FRAMES:]
        faults = int(faults) if faults else None
        state = state.decode() or None
        wchan = wchan.decode(errors="replace") or None
        if faults:
            kind = "paging"
        elif not frames:
            kind = "uninterruptible" if state == "D" else "unknown"
        elif any(OURS.search(frame) for frame in frames):
            kind = "ours"
        else:
            kind = "other"
        found.append(Stall(int(ms), kind, frames[:8], _epoch(time.decode()) if time else None, faults, state, wchan))
    return found


def stop_windows(records):
    """Return the (begin, end) seconds since the epoch of each "stop" fault, with SLACK_S added.

    `records` are the fault records of the soak run. A stop with no end lasts
    to the end of the run.
    """
    windows = []
    begin = None
    for record in records:
        if record.get("kind") != "stop":
            continue
        time = _epoch(record["time"].removesuffix("Z"))
        if record.get("event") == "begin":
            begin = time
        elif record.get("event") == "end" and begin is not None:
            windows.append((begin - SLACK_S, time + SLACK_S))
            begin = None
    if begin is not None:
        windows.append((begin - SLACK_S, float("inf")))
    return windows


def planned(found, windows, limit_ms):
    """Return `found` with the time in a planned stop taken out of each stall.

    A stall that is not longer than `limit_ms` without that time gets the kind
    "stopped". A longer one keeps its kind and gets the rest as its length.
    """
    result = []
    for stall in found:
        if stall.at is None:
            result.append(stall)
            continue
        begin = stall.at - stall.ms / 1000
        inside = sum(max(0.0, min(stall.at, end) - max(begin, start)) for start, end in windows)
        if inside <= 0:
            result.append(stall)
        elif stall.ms - inside * 1000 <= limit_ms:
            result.append(stall._replace(kind="stopped"))
        else:
            result.append(stall._replace(ms=round(stall.ms - inside * 1000)))
    return result
