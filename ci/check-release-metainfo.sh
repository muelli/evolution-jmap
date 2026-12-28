#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Checks that the AppStream metainfo file lists a <release> for a tag. A
# release with no entry here ships with no changelog in GNOME Software, KDE
# Discover and Flathub. The release workflow runs this before it builds, so a
# missed metainfo update fails the tag push instead of shipping silently.
#
# Usage: ci/check-release-metainfo.sh <tag> [metainfo-file]
#   <tag>            a git tag, for example v0.7.0 or v0.8.2-rc1
#   [metainfo-file]  defaults to the project's own metainfo file
set -euo pipefail

tag="${1:?usage: ci/check-release-metainfo.sh <tag> [metainfo-file]}"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
metainfo="${2:-${script_dir}/../data/org.gnome.Evolution.Extension.evolution-jmap.metainfo.xml}"
# AppStream sorts 0.8.2-rc1 above 0.8.2, but 0.8.2~rc1 below it.
version="${tag#v}"
version="${version/-rc/\~rc}"

command -v python3 >/dev/null 2>&1 ||
    { echo "check-release-metainfo.sh: python3 is required" >&2; exit 1; }

python3 - "$metainfo" "$version" <<'PYEOF'
import sys
import xml.etree.ElementTree as ET

metainfo_path, version = sys.argv[1], sys.argv[2]
tree = ET.parse(metainfo_path)
versions = [r.get("version") for r in tree.getroot().findall("./releases/release")]
if version not in versions:
    known = ", ".join(versions) or "(none)"
    print(
        f'check-release-metainfo.sh: no <release version="{version}"> in '
        f"{metainfo_path}; known versions: {known}",
        file=sys.stderr,
    )
    sys.exit(1)
print(f'check-release-metainfo.sh: {metainfo_path} has a <release version="{version}"> entry')
PYEOF
