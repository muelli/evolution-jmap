#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Give each file of a release directory its GitHub asset name, then write
# SHA256SUMS for the files.
#
#   ci/release-checksums.sh DIST_DIR
#
# GitHub changes "~" to "." in the name of a release asset. The package of a
# release candidate is "evolution-jmap_0.8.2~rc4_amd64.deb", but a user
# downloads "evolution-jmap_0.8.2.rc4_amd64.deb". The rename happens here,
# before the attestation and the upload, so that SHA256SUMS, the attested
# names and the asset names are the same. The bytes do not change, and the
# APT repository takes its file names from the control fields.
set -euo pipefail

dist="${1:?usage: release-checksums.sh DIST_DIR}"
cd "$dist"

for file in *~*; do
    [ -e "$file" ] || continue
    asset="${file//\~/.}"
    if [ -e "$asset" ]; then
        echo "release-checksums: $file and $asset have the same asset name" >&2
        exit 1
    fi
    mv -- "$file" "$asset"
done

rm -f SHA256SUMS
files=()
for file in *; do
    [ -f "$file" ] && files+=("$file")
done
[ "${#files[@]}" -gt 0 ] || { echo "release-checksums: $dist has no files" >&2; exit 1; }
sha256sum -- "${files[@]}" > SHA256SUMS.new
mv SHA256SUMS.new SHA256SUMS
