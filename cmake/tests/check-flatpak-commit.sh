#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# ci/flatpak.sh stages the source tree without .git, so it runs
# ci/flatpak-commit.sh first, in the real checkout, and writes the result
# into the stage. This test checks that helper on its own, against a
# throwaway repository, both clean and with an uncommitted change.
set -euo pipefail

# A git hook in a linked worktree exports GIT_DIR. Without this, the commands
# below change the real repository.
# shellcheck disable=SC2046 # One word for each variable name.
unset $(git rev-parse --local-env-vars)

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../ci/flatpak-commit.sh"

repo="$(mktemp -d)"
trap 'rm -rf "$repo"' EXIT

git -C "$repo" init --quiet
git -C "$repo" config user.email "test@example.com"
git -C "$repo" config user.name "Test"
echo one >"$repo/file"
git -C "$repo" add file
git -C "$repo" commit --quiet -m "first commit"

want="$(git -C "$repo" rev-parse --short=12 HEAD)"
got="$("$script" "$repo")"
[[ "$got" == "$want" ]] ||
	{ echo "FAIL: clean tree: want $want, got $got" >&2; exit 1; }

echo two >"$repo/file"
got="$("$script" "$repo")"
[[ "$got" == "$want-dirty" ]] ||
	{ echo "FAIL: dirty tree: want $want-dirty, got $got" >&2; exit 1; }

echo "check-flatpak-commit.sh: both cases passed"
