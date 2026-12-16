#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Download one released evolution-jmap package from the project APT
# repository, and check it as apt does: the key fingerprint, the signature of
# InRelease, the hash of Packages, and the hash of the package.
#
# Usage: ci/gui-scenario/fetch-release.sh VERSION DIR
# Writes DIR/evolution-jmap_VERSION_amd64.deb and prints its path.
# A package that is already in DIR is checked again, not downloaded again.

set -euo pipefail

if [ "$#" -ne 2 ]; then
	echo "usage: ci/gui-scenario/fetch-release.sh VERSION DIR" >&2
	exit 2
fi
version="$1"
dir="$2"
repo="${EVOLUTION_JMAP_APT_URL:-https://muelli.github.io/evolution-jmap}"
suite="${EVOLUTION_JMAP_APT_SUITE:-testing}"
# The same fingerprint as in README.md and docs/apt-repository.md.
fingerprint="41FCC42DD98EDAB731317DA4E5A7D5135E2D3305"

mkdir -p "$dir"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -fsSL "$repo/evolution-jmap-archive-keyring.asc" -o "$work/key.asc"
gpg --homedir "$work" --batch --quiet --dearmor -o "$work/key.gpg" "$work/key.asc"
found="$(gpg --homedir "$work" --batch --quiet --with-colons --show-keys "$work/key.gpg" |
	awk -F: '$1 == "fpr" { print $10; exit }')"
if [ "$found" != "$fingerprint" ]; then
	echo "fetch-release: the key has fingerprint $found, not $fingerprint" >&2
	exit 1
fi

curl -fsSL "$repo/dists/$suite/InRelease" -o "$work/InRelease"
gpgv --keyring "$work/key.gpg" --output "$work/Release" "$work/InRelease" 2>"$work/gpgv.log" || {
	cat "$work/gpgv.log" >&2
	echo "fetch-release: the signature of InRelease is not good" >&2
	exit 1
}

packages_path="main/binary-amd64/Packages"
want="$(awk -v path="$packages_path" '
	/^SHA256:/ { in_sha = 1; next }
	/^[^ ]/ { in_sha = 0 }
	in_sha && $3 == path { print $1 }' "$work/Release")"
curl -fsSL "$repo/dists/$suite/$packages_path" -o "$work/Packages"
if [ -z "$want" ] || [ "$(sha256sum <"$work/Packages" | cut -d' ' -f1)" != "$want" ]; then
	echo "fetch-release: Packages does not have the hash that InRelease gives" >&2
	exit 1
fi

read -r filename sha256 < <(awk -v version="$version" '
	/^Package: / { package = $2 }
	/^Version: / { found = (package == "evolution-jmap" && $2 == version) }
	found && /^Filename: / { filename = $2 }
	found && /^SHA256: / { sha = $2 }
	/^$/ { if (filename != "" && sha != "") { print filename, sha; exit } found = 0 }
	END { if (filename != "" && sha != "") print filename, sha }' "$work/Packages" | head -n 1) || true
if [ -z "${filename:-}" ]; then
	echo "fetch-release: suite $suite has no evolution-jmap $version" >&2
	exit 1
fi

target="$dir/evolution-jmap_${version}_amd64.deb"
if [ ! -f "$target" ] || [ "$(sha256sum <"$target" | cut -d' ' -f1)" != "$sha256" ]; then
	curl -fsSL "$repo/$filename" -o "$work/package.deb"
	mv "$work/package.deb" "$target"
fi
if [ "$(sha256sum <"$target" | cut -d' ' -f1)" != "$sha256" ]; then
	echo "fetch-release: $filename does not have the hash that Packages gives" >&2
	exit 1
fi
echo "$target"
