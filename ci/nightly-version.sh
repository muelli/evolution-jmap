#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Print the .deb version of a nightly build.
#
#   ci/nightly-version.sh [COMMIT [LAST_TAG]]
#
# The version sorts above the last release and below the next one:
#   after v0.7.2      0.8.0~~git<UTC time>.<short sha>
#   after v0.8.0-rc1  0.8.0~rc1+git<UTC time>.<short sha>
# A release candidate must therefore use the deb version `0.8.0~rc1`.
set -euo pipefail

commit="${1:-HEAD}"
tag="${2:-}"

if [ -z "$tag" ]; then
    # With versionsort.suffix, v0.8.0-rc1 sorts before v0.8.0.
    tag="$(git -c versionsort.suffix=-rc tag --list 'v[0-9]*' --sort=-v:refname | head -n1)"
fi
[[ "$tag" =~ ^v([0-9]+)\.([0-9]+)\.([0-9]+)(-rc([0-9]+))?$ ]] \
    || { echo "nightly-version: unusable tag '$tag'" >&2; exit 1; }
major="${BASH_REMATCH[1]}" minor="${BASH_REMATCH[2]}" patch="${BASH_REMATCH[3]}"
rc="${BASH_REMATCH[5]}"

stamp="$(TZ=UTC git show -s --format=%cd --date=format-local:%Y%m%d%H%M%S "$commit")"
sha="$(git rev-parse --short=8 "$commit")"

if [ -n "$rc" ]; then
    echo "${major}.${minor}.${patch}~rc${rc}+git${stamp}.${sha}"
else
    echo "${major}.$((minor + 1)).0~~git${stamp}.${sha}"
fi
