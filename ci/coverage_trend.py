#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Compares two `cargo llvm-cov report --summary-only` outputs and reports
# the change in coverage. `ci/coverage.sh` writes one such file per run;
# the `coverage` job of `ci.yml` keeps the previous successful run's copy
# as an artifact and passes both files here, so that a drop is visible
# between two runs. Report-only: this never fails the build.
#
# Usage: coverage_trend.py <current-summary> [previous-summary]
import re
import sys

TOTAL_ROW = re.compile(r"^TOTAL\s+(.*)$", re.MULTILINE)
METRICS = ("region", "function", "line", "branch")
LABELS = {"region": "region", "function": "function", "line": "line", "branch": "branch"}


def parse_total(text):
    """The four cover percentages of the TOTAL row, keyed by metric name.

    A metric with no branches at all reports "-" instead of a percentage;
    that metric is None. Returns None when the text has no TOTAL row.
    """
    match = TOTAL_ROW.search(text)
    if not match:
        return None
    columns = match.group(1).split()
    # Regions, Missed, Cover, Functions, Missed, Executed, Lines, Missed, Cover, Branches, Missed, Cover
    cover_at = {"region": 2, "function": 5, "line": 8, "branch": 11}
    result = {}
    for metric, index in cover_at.items():
        value = columns[index]
        result[metric] = None if value == "-" else float(value.rstrip("%"))
    return result


def format_trend(previous, current):
    lines = []
    if previous is None:
        lines.append("No previous run to compare; this is the first measurement.")
        for metric in METRICS:
            value = current[metric]
            shown = "no branches" if value is None else f"{value:.2f}%"
            lines.append(f"- {LABELS[metric]} coverage: {shown}")
        return "\n".join(lines) + "\n"

    dropped = []
    for metric in METRICS:
        before, after = previous[metric], current[metric]
        if before is None and after is None:
            lines.append(f"- {LABELS[metric]} coverage: no branches in either run")
            continue
        if before is None or after is None:
            shown = "no branches" if after is None else f"{after:.2f}%"
            lines.append(f"- {LABELS[metric]} coverage: {shown} (no prior figure to compare)")
            continue
        delta = after - before
        sign = "+" if delta >= 0 else ""
        lines.append(f"- {LABELS[metric]} coverage: {after:.2f}% ({sign}{delta:.2f})")
        if delta < 0:
            dropped.append((metric, delta))

    if dropped:
        lines.append("")
        for metric, delta in dropped:
            lines.append(f"dropped: {LABELS[metric]} coverage fell by {-delta:.2f} points")
    return "\n".join(lines) + "\n"


def main():
    if len(sys.argv) not in (2, 3):
        print(f"usage: {sys.argv[0]} <current-summary> [previous-summary]", file=sys.stderr)
        return 2
    with open(sys.argv[1], encoding="utf-8") as handle:
        current = parse_total(handle.read())
    if current is None:
        print("no TOTAL row in the current summary", file=sys.stderr)
        return 2
    previous = None
    if len(sys.argv) == 3:
        with open(sys.argv[2], encoding="utf-8") as handle:
            previous = parse_total(handle.read())
    print(format_trend(previous, current))
    return 0


if __name__ == "__main__":
    sys.exit(main())
