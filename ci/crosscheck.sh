#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Cross-check of our JSContact/JSCalendar mapping against vcard-rs and
# ical-rs (crate jmap-crosscheck), plus the recurrence expansion of every
# dumped case with the host's libical, the library EDS expands with.
# This check does not gate the build.
#
# The libical comparison has known differences. It fails only when more
# cases differ than LIBICAL_KNOWN_DIFFS. Without libical.so.3 it is skipped.
#
# Usage: ci/crosscheck.sh [output-directory]   (default: build/crosscheck)

set -euo pipefail
cd "$(dirname "$0")/.."

out=$(realpath -m "${1:-build/crosscheck}")
rm -rf "$out"
mkdir -p "$out"

LIBICAL_KNOWN_DIFFS=${LIBICAL_KNOWN_DIFFS:-50}

cd rust
cargo test -p evolution-jmap-crosscheck 2>&1 | tee "$out/cargo-test.log"
cargo run -q -p evolution-jmap-crosscheck --example ical_dump -- "$out/cases" \
    > "$out/ical-rs-diffs.tsv"

if ! python3 -c 'import ctypes; ctypes.CDLL("libical.so.3")' 2>/dev/null; then
    echo "crosscheck: libical.so.3 not found, libical comparison skipped"
    exit 0
fi

status=0
python3 -I crates/jmap-crosscheck/libical_expand.py "$out/cases" \
    > "$out/libical.txt" || status=$?
summary=$(tail -n 1 "$out/libical.txt")
echo "crosscheck: libical: $summary (known: $LIBICAL_KNOWN_DIFFS)"
if [ "$status" -gt 1 ]; then
    exit "$status"
fi
differ=$(sed -n 's/^[0-9]* cases, \([0-9]*\) differ$/\1/p' <<<"$summary")
if [ -z "$differ" ]; then
    echo "crosscheck: libical_expand.py printed no summary line" >&2
    exit 1
fi
if [ "$differ" -gt "$LIBICAL_KNOWN_DIFFS" ]; then
    echo "crosscheck: more libical differences than known, see $out/libical.txt" >&2
    exit 1
fi
