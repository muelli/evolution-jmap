#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The Flatpak extension must have the same files as the .deb. This test runs
# the install commands of the Flatpak manifest on the modules of this build,
# with no flatpak-builder. The result must be exactly the list that
# ci/flatpak.sh checks in the sandbox. Each file of the .deb below its prefix
# must be in the result too.
#
# Usage: check-flatpak-content.sh <build dir> <cmake> <package file>...
set -euo pipefail

build="$1"
cmake="$2"
shift 2
here="$(cd "$(dirname "$0")" && pwd)"
source="$(cd "$here/../.." && pwd)"
manifest="$source/packaging/flatpak/org.gnome.Evolution.Extension.evolution-jmap.from-source.yml"

fail() { echo "FAIL: $*" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export FLATPAK_DEST="$work/extension"

# The same configuration as in the manifest. The modules and the catalogues
# come from the build that this test belongs to.
"$cmake" -S "$source" -B "$work/_flatpak-build" -DFORCE_INSTALL_PREFIX=ON \
	-DCMAKE_INSTALL_PREFIX="$FLATPAK_DEST" >"$work/configure.log" 2>&1 ||
	{ cat "$work/configure.log" >&2; fail "cmake does not configure"; }
rm -rf "$work/_flatpak-build/cargo-target" "$work/_flatpak-build/translations"
ln -s "$build/cargo-target" "$work/_flatpak-build/cargo-target"
ln -s "$build/translations" "$work/_flatpak-build/translations"

# Only the commands that install files. All of them name the source files
# relative to the source tree, and the build tree as _flatpak-build.
sed -n '/^  - name: evolution-jmap$/,/^    sources:$/s/^      - //p' "$manifest" |
	grep -E '^(cmake --install|install -D) ' >"$work/commands" ||
	fail "no install command in $manifest"
sed -i "s|_flatpak-build|$work/_flatpak-build|g; s|^cmake |\"$cmake\" |" "$work/commands"
(cd "$source" && bash -euo pipefail "$work/commands") >"$work/install.log" 2>&1 ||
	{ cat "$work/install.log" >&2; fail "an install command of the manifest failed"; }

(cd "$FLATPAK_DEST" && find . -type f | sed 's|^\./||' | sort) >"$work/installed"
"$source/ci/flatpak.sh" --list | sort >"$work/expected"
diff -u "$work/expected" "$work/installed" ||
	fail "the manifest (+) and the list in ci/flatpak.sh (-) are different"

# The .deb has its modules in the directories of the distribution, and its
# licence files in /usr/share/doc. So compare by the name of the file, and the
# catalogues by their language too.
key() { sed -E 's|.*/([^/]+/LC_MESSAGES/[^/]+)$|\1|; t; s|.*/||'; }
key <"$work/installed" | sort >"$work/names"
for file in "$@"; do
	case "$file" in
	# These two are only for Debian.
	*/changelog.gz | */lintian/overrides/*) continue ;;
	esac
	grep -qxF "$(key <<<"$file")" "$work/names" ||
		fail "the .deb has $file, but the Flatpak extension does not"
done

echo "check-flatpak-content.sh: $(wc -l <"$work/installed") files, as in ci/flatpak.sh and in the .deb"
