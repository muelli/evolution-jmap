#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script is the one authoritative list of Evolution/EDS build
# dependencies, for Ubuntu 26.04 and its 3.56 series.
# CI's build job uses this script.
# This script is also the reference list for the runner VM and for the CI
# container image.
# This script uses apt, for Debian and Ubuntu.
# sudo runs only when the user is not already root.

set -euo pipefail

SUDO=""
[ "$(id -u)" -eq 0 ] || SUDO="sudo"

$SUDO apt-get update -q
$SUDO apt-get install -y --no-install-recommends \
    cmake \
    ninja-build \
    pkg-config \
    libclang-dev \
    libglib2.0-dev \
    libgtk-3-dev \
    libcamel1.2-dev \
    libedataserver1.2-dev \
    libebackend1.2-dev \
    libebook1.2-dev \
    libedata-book1.2-dev \
    libecal2.0-dev \
    libedata-cal2.0-dev \
    evolution-dev \
    libgtksourceview-4-dev \
    lintian
