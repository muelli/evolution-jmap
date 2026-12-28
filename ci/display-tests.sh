#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Runs the unit tests of the dialogs and the settings pages on a virtual
# display. Without a display, these tests skip and report success. Thus a skip
# is a failure here. Needs the EDS headers: run ci/install-deps.sh first.

set -euo pipefail
cd "$(dirname "$0")/.."

SUDO=""
[ "$(id -u)" -eq 0 ] || SUDO="sudo"
if ! command -v xvfb-run >/dev/null || ! command -v dbus-run-session >/dev/null; then
    $SUDO apt-get update -q
    $SUDO apt-get install -y --no-install-recommends xvfb xauth dbus-daemon
fi

# The package installs this file. A test needs it where GtkSourceView looks.
data=$(mktemp -d)
log=$(mktemp)
trap 'rm -rf "$data" "$log"' EXIT
install -D -m 0644 -t "$data/gtksourceview-4/language-specs" rust/crates/jmap-ui/sieve.lang
export XDG_DATA_DIRS="$data:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"

# A skipped test counts as passed, so only its output shows the skip. The
# harness loses the output of the GTK thread, so do not let it capture.
# One thread, because GTK is not thread-safe.
status=0
(cd rust && xvfb-run -a dbus-run-session -- cargo test --locked --no-fail-fast \
    -p jmap-ui -p jmap-config -p evo-sys -- --test-threads=1 --nocapture) >"$log" 2>&1 || status=$?
grep -E 'Running |^test result:|FAILED$|^error' "$log" || true
if [ "$status" -ne 0 ]; then
    tail -n 200 "$log"
    exit "$status"
fi
if skipped=$(grep -cE 'skipp(ed|ing): no display' "$log"); then
    echo "error: $skipped tests skipped, because GTK found no display" >&2
    exit 1
fi
