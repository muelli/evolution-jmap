#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Wait until the published APT repository has the package of a release tag.
#
#   ci/apt-wait-version.sh TAG
#
# A release candidate (v0.8.2-rc4, package version 0.8.2~rc4) must be in the
# `testing` suite. A final release (v0.8.2) must be in `testing` and in
# `stable`. The script fails when the time is over.
#
# APT_WAIT_URL       the site, default https://muelli.github.io/evolution-jmap/
# APT_WAIT_TIMEOUT   seconds to wait, default 2400
# APT_WAIT_INTERVAL  seconds between two reads, default 30
set -euo pipefail

tag="${1:?usage: apt-wait-version.sh TAG}"
url="${APT_WAIT_URL:-https://muelli.github.io/evolution-jmap/}"
timeout="${APT_WAIT_TIMEOUT:-2400}"
interval="${APT_WAIT_INTERVAL:-30}"

die() { echo "apt-wait-version: $*" >&2; exit 1; }

if [[ "$tag" =~ ^v([0-9]+\.[0-9]+\.[0-9]+)-(rc[0-9]+)$ ]]; then
    version="${BASH_REMATCH[1]}~${BASH_REMATCH[2]}"
    suites="testing"
elif [[ "$tag" =~ ^v([0-9]+\.[0-9]+\.[0-9]+)$ ]]; then
    version="${BASH_REMATCH[1]}"
    suites="testing stable"
else
    die "$tag is not a release tag (vX.Y.Z or vX.Y.Z-rcN)"
fi

# True if the Packages file of SUITE lists evolution-jmap at $version.
has_version() {
    local packages="${url}dists/$1/main/binary-amd64/Packages"
    # GitHub Pages caches for some minutes. A new query string is a new URL.
    case "$packages" in http://*|https://*) packages="$packages?t=$(date +%s)" ;; esac
    curl -fsSL "$packages" 2>/dev/null | awk -v want="$version" '
        /^$/ { pkg = ""; next }
        /^Package:/ { pkg = $2 }
        /^Version:/ && pkg == "evolution-jmap" && $2 == want { found = 1 }
        END { exit !found }'
}

deadline=$(( $(date +%s) + timeout ))
for suite in $suites; do
    until has_version "$suite"; do
        if [ "$(date +%s)" -ge "$deadline" ]; then
            die "the $suite suite at $url does not have evolution-jmap $version after ${timeout} s"
        fi
        sleep "$interval"
    done
    echo "apt-wait-version: the $suite suite has evolution-jmap $version"
done
