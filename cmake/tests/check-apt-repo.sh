#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# ci/apt-repo.sh builds the APT repository for GitHub Pages, which has a
# size limit of 1 GB. This test builds a repository from small packages and
# checks that
#   - the nightly suite has the debug packages of the newest 5 builds only,
#   - a release keeps its debug package,
#   - the script fails when the site is larger than the limit.
#
#   check-apt-repo.sh [APT_FTPARCHIVE_DIR]
#
# APT_FTPARCHIVE_DIR is put first on PATH, for a machine without apt-utils.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../ci/apt-repo.sh"
[ -n "${1:-}" ] && PATH="$1:$PATH"
work="$(mktemp -d)"
export GNUPGHOME="$work/gnupg"
mkdir -m 700 "$GNUPGHOME"
trap 'gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf "$work"' EXIT

gpg --batch --quiet --passphrase '' --quick-gen-key 'apt-repo test <test@example.org>' ed25519 sign never
APT_SIGNING_KEY="$(gpg --batch --armor --export-secret-keys)"
export APT_SIGNING_KEY
# The same package in two suites must have the same bytes, so fix its time.
export SOURCE_DATE_EPOCH=1764547200

# Builds a package NAME at VERSION into FILE.
deb() {
    local name="$1" version="$2" file="$3" root="$work/root"
    rm -rf "$root"
    mkdir -p "$root/DEBIAN" "$root/usr/share/doc/$name"
    printf '%s %s\n' "$name" "$version" > "$root/usr/share/doc/$name/version"
    cat > "$root/DEBIAN/control" <<EOF
Package: $name
Version: $version
Architecture: amd64
Maintainer: Test <test@example.org>
Description: test package
EOF
    dpkg-deb --root-owner-group -Zgzip --build "$root" "$file" >/dev/null
}

debs="$work/debs"
mkdir -p "$debs/stable" "$debs/testing" "$debs/nightly"
deb evolution-jmap 0.8.1 "$debs/stable/evolution-jmap_0.8.1_amd64.deb"
deb evolution-jmap 0.8.1 "$debs/testing/evolution-jmap_0.8.1_amd64.deb"
deb evolution-jmap-dbgsym 0.8.1 "$debs/testing/evolution-jmap-dbgsym_0.8.1_amd64.ddeb"

# Seven nightly builds. The order of the file names is not the version order:
# rc10 sorts after rc9 for dpkg.
nightly=(
    0.8.2~rc9+git20261201000000.a1
    0.8.2~rc9+git20261202000000.a2
    0.8.2~rc9+git20261203000000.a3
    0.8.2~rc10+git20261204000000.a4
    0.8.2~rc10+git20261205000000.a5
    0.8.2~rc10+git20261206000000.a6
    0.8.2~rc10+git20261207000000.a7
)
for ver in "${nightly[@]}"; do
    deb evolution-jmap "$ver" "$debs/nightly/evolution-jmap_${ver}_amd64.deb"
    deb evolution-jmap-dbgsym "$ver" "$debs/nightly/evolution-jmap-dbgsym_${ver}_amd64.ddeb"
done

fail=0
check() {
    if ! eval "$1"; then
        echo "FAIL: $2" >&2
        fail=1
    fi
}

# The versions of PACKAGE in the Packages file of SUITE, one per line, sorted.
versions() {
    awk -v want="$2" '/^Package:/ { pkg = $2 } /^Version:/ && pkg == want { print $2 }' \
        "$work/site/dists/$1/main/binary-amd64/Packages" | sort
}

APT_SITE_LIMIT=100000000 "$script" "$debs" "$work/site" > "$work/out" 2>&1 || {
    echo "FAIL: apt-repo.sh failed:" >&2
    cat "$work/out" >&2
    exit 1
}

want_dbgsym="$(printf '%s\n' "${nightly[@]:2}" | sort)"
check '[ "$(versions nightly evolution-jmap | wc -l)" -eq 7 ]' \
    "the nightly suite does not have all 7 packages"
check '[ "$(versions nightly evolution-jmap-dbgsym)" = "$want_dbgsym" ]' \
    "the nightly suite does not have the debug packages of exactly the newest 5 builds: $(versions nightly evolution-jmap-dbgsym | tr '\n' ' ')"
check '[ -z "$(find "$work/site/pool" -name "*dbgsym*git2026120[12]*")" ]' \
    "the pool has a debug package of an older nightly build"
check '[ "$(versions testing evolution-jmap-dbgsym)" = 0.8.1 ]' \
    "the testing suite lost the debug package of a release"

# A site above the limit is an error.
if APT_SITE_LIMIT=1000 "$script" "$debs" "$work/site2" > "$work/out" 2>&1; then
    echo "FAIL: apt-repo.sh passed with a site above APT_SITE_LIMIT" >&2
    fail=1
elif ! grep -q "limit" "$work/out"; then
    echo "FAIL: apt-repo.sh failed, but not for the size limit:" >&2
    cat "$work/out" >&2
    fail=1
fi

exit "$fail"
