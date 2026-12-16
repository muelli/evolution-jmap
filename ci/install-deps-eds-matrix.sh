#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script lists the Fedora (dnf) build dependencies of ci/eds-matrix.sh.
# The eds-version-matrix job of ci.yml and docs/eds-version-matrix.md use
# this script, so the two lists cannot differ.
# The script does not install Rust: the job installs it with rustup.
# sudo runs only when the user is not already root.

set -euo pipefail

SUDO=""
[ "$(id -u)" -eq 0 ] || SUDO="sudo"

# evo-sys binds gtksourceview 4 for the Sieve editor of jmap-ui.
$SUDO dnf -y install \
	git \
	gcc \
	clang-devel \
	pkgconf-pkg-config \
	evolution-data-server-devel \
	evolution-devel \
	gtksourceview4-devel
