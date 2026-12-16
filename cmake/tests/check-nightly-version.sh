#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# A nightly .deb must sort above the last release and below the next one.
# This test builds the nightly versions for several last tags and compares
# them with dpkg. It runs in a git checkout.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../ci/nightly-version.sh"
cd "$here"

n_a="$("$script" HEAD v0.7.2)"
n_b="$("$script" HEAD v0.8.0-rc1)"
n_c="$("$script" HEAD v0.8.0-rc2)"
n_d="$("$script" HEAD v0.8.0)"

# Each line must be true: the left version is lower than the right one.
ordered=(
    "0.7.2 $n_a"
    "$n_a 0.8.0~rc1"
    "0.8.0~rc1 $n_b"
    "$n_b 0.8.0~rc2"
    "0.8.0~rc2 $n_c"
    "$n_c 0.8.0"
    "0.8.0 $n_d"
    "$n_d 0.9.0~rc1"
)
fail=0
printf '%-48s %s\n' "LOWER" "HIGHER"
for pair in "${ordered[@]}"; do
    read -r low high <<<"$pair"
    if dpkg --compare-versions "$low" lt "$high"; then
        printf '%-48s %s\n' "$low" "$high"
    else
        printf 'FAIL: %s is not lower than %s\n' "$low" "$high" >&2
        fail=1
    fi
done
# Two builds of different commits order by time.
older="0.8.0~~git20260101000000.aaaaaaaa"
newer="0.8.0~~git20260102000000.00000000"
dpkg --compare-versions "$older" lt "$newer" || { echo "FAIL: time order" >&2; fail=1; }
exit "$fail"
