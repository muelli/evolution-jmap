#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# GitHub changes "~" to "." in the name of a release asset. The release
# directory must thus use the asset names, so that `sha256sum --check
# SHA256SUMS` finds each downloaded file. This test runs
# ci/release-checksums.sh on a release directory of a candidate.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../ci/release-checksums.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

dist="$work/dist"
mkdir "$dist"
printf 'deb' > "$dist/evolution-jmap_0.8.2~rc4_amd64.deb"
printf 'ddeb' > "$dist/evolution-jmap-dbgsym_0.8.2~rc4_amd64.ddeb"
printf 'tar' > "$dist/evolution-jmap-v0.8.2-rc4.tar.xz"
printf 'bin' > "$dist/jmap-mockd"

"$script" "$dist"

fail=0
check() {
    if ! eval "$1"; then
        echo "FAIL: $2" >&2
        fail=1
    fi
}

check '[ -e "$dist/evolution-jmap_0.8.2.rc4_amd64.deb" ]' \
    "the package does not have its asset name"
check '[ -e "$dist/evolution-jmap-dbgsym_0.8.2.rc4_amd64.ddeb" ]' \
    "the dbgsym package does not have its asset name"
check '! compgen -G "$dist/*~*" >/dev/null' \
    "a file name in the release directory still has a \"~\""
check '! grep -q "~" "$dist/SHA256SUMS"' \
    "SHA256SUMS still names a file with a \"~\""
check '[ "$(wc -l < "$dist/SHA256SUMS")" -eq 4 ]' \
    "SHA256SUMS does not name the 4 files"
check 'grep -q "  evolution-jmap_0.8.2.rc4_amd64.deb$" "$dist/SHA256SUMS"' \
    "SHA256SUMS does not name the package by its asset name"
check 'grep -q "^$(printf deb | sha256sum | cut -d" " -f1)  evolution-jmap_0.8.2.rc4_amd64.deb$" "$dist/SHA256SUMS"' \
    "the checksum of the package is not the checksum of its bytes"

# A user downloads the assets into a directory and checks them there.
check '(cd "$dist" && sha256sum --check --quiet SHA256SUMS)' \
    "sha256sum --check fails in the release directory"

# A second run on the same directory must not checksum SHA256SUMS itself.
"$script" "$dist"
check '! grep -q "  SHA256SUMS$" "$dist/SHA256SUMS"' \
    "SHA256SUMS names itself after a second run"

exit "$fail"
