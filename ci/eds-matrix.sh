#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# See docs/eds-version-matrix.md for details.
# This script runs the same crate set that cmake/Rust.cmake's rust-test-eds
# CTest target runs, including the layout checks in eds-sys and evo-sys.
# It runs that crate set against whatever EDS pkg-config resolves, inside
# the container the script runs in.
# The 3.56 leg is the existing build job's ctest run, on the Ubuntu 26.04
# headers.
# This script covers the other legs.
# ci.yml's eds-version-matrix job invokes this script.

set -euo pipefail
cd "$(dirname "$0")/../rust"

CRATES=(
    -p eds-sys -p evo-sys
    -p jmap-backend-core
    -p jmap-backend-book -p jmap-backend-cal -p jmap-mail
    -p jmap-backend-collection -p jmap-config -p jmap-ui
)

if ! cargo clippy --version >/dev/null 2>&1 && command -v rustup >/dev/null 2>&1; then
    rustup component add clippy
fi

cargo clippy --locked "${CRATES[@]}" --all-targets -- -D warnings

# --no-fail-fast: one run shows every test that a new EDS breaks.
#
# jmap-ui runs apart from the rest, one test at a time. Its tests build GTK
# objects straight from test functions, and the default test harness gives
# every test its own thread. GTK is not thread-safe: two threads that build a
# GTK object at the same time can corrupt process-wide GTK state and crash.
status=0
cargo test --locked --no-fail-fast -p eds-sys -p evo-sys -p jmap-backend-core \
    -p jmap-backend-book -p jmap-backend-cal -p jmap-mail \
    -p jmap-backend-collection -p jmap-config || status=$?
cargo test --locked --no-fail-fast -p jmap-ui -- --test-threads=1 || status=$?
exit "$status"
