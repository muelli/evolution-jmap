#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Prints the short commit of a git checkout, with "-dirty" if a tracked file
# differs from HEAD. ci/flatpak.sh runs this against the real checkout before
# it stages a copy without .git, and writes the result into the stage, so the
# Flatpak build can name the commit it built instead of jmap-backend-core's
# build.rs falling back to "unknown".
#
# Usage: ci/flatpak-commit.sh <repo-root>
set -euo pipefail

[[ $# -eq 1 ]] || { echo "usage: ci/flatpak-commit.sh <repo-root>" >&2; exit 1; }
repo="$1"

commit="$(git -C "${repo}" rev-parse --short=12 HEAD)"
if [[ -n "$(git -C "${repo}" status --porcelain --untracked-files=no)" ]]; then
	commit="${commit}-dirty"
fi
echo "${commit}"
