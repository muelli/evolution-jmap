#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The release workflow waits with ci/apt-wait-version.sh until the APT
# repository has the version of the tag. This test runs it on a site in a
# local directory, read through file:// URLs.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../ci/apt-wait-version.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Writes a Packages file for SUITE with the given evolution-jmap versions.
packages() {
    local suite="$1"; shift
    local dir="$work/site/dists/$suite/main/binary-amd64"
    mkdir -p "$dir"
    : > "$dir/Packages"
    for ver in "$@"; do
        printf 'Package: evolution-jmap\nVersion: %s\nArchitecture: amd64\n\n' "$ver" >> "$dir/Packages"
        printf 'Package: evolution-jmap-dbgsym\nVersion: %s\nArchitecture: amd64\n\n' "$ver" >> "$dir/Packages"
    done
}

run() {
    APT_WAIT_URL="file://$work/site/" APT_WAIT_TIMEOUT=2 APT_WAIT_INTERVAL=1 \
        "$script" "$@" > "$work/out" 2>&1
}

fail=0
expect() {
    local want="$1" what="$2"; shift 2
    if run "$@"; then got=0; else got=1; fi
    if [ "$got" != "$want" ]; then
        echo "FAIL: $what (exit $got, want $want)" >&2
        sed 's/^/  /' "$work/out" >&2
        fail=1
    fi
}

# A release candidate goes to testing only.
packages testing 0.8.2~rc3
packages stable 0.8.1
expect 1 "an rc tag passes while testing still has the old version" v0.8.2-rc4
packages testing 0.8.2~rc3 0.8.2~rc4
expect 0 "an rc tag fails when testing has its version" v0.8.2-rc4

# A version that only starts with the wanted one is not it.
packages testing 0.8.2~rc40
expect 1 "0.8.2~rc40 counts as 0.8.2~rc4" v0.8.2-rc4

# Only the main package counts, not the dbgsym package.
dir="$work/site/dists/testing/main/binary-amd64"
printf 'Package: evolution-jmap-dbgsym\nVersion: 0.8.2~rc5\n\n' > "$dir/Packages"
expect 1 "the dbgsym package alone counts as the release" v0.8.2-rc5

# A final release must be in stable and in testing.
packages testing 0.8.2~rc4 0.8.2
packages stable 0.8.1
expect 1 "a final tag passes while stable still has the old version" v0.8.2
packages stable 0.8.1 0.8.2
expect 0 "a final tag fails when stable and testing have its version" v0.8.2
packages testing 0.8.2~rc4
expect 1 "a final tag passes while testing does not have it" v0.8.2

# A tag that is not a release version is an error, not a wait.
expect 1 "a tag that is not a version passes" nightly

exit "$fail"
