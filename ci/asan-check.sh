#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script runs the test suites of the FFI crates under AddressSanitizer.
# ASan intercepts malloc for the whole process, on the C side (GLib, Camel,
# EDS) as well as the Rust side, so it catches heap corruption and
# use-after-free across the FFI boundary, including in code neither this
# project nor its Rust tests own directly.
# A test binary that hits a memory error fails with exit code 1, and so
# does this script. It runs on a schedule, not on every push: it needs a
# nightly toolchain and a second build of each crate.
#
# Leak detection is off here (ASAN_OPTIONS=detect_leaks=0): ci/leak-check.sh
# already covers leaks, with its own suppressions for GLib and EDS
# allocations this project does not own. This script is only for
# corruption and use-after-free.
#
# This script needs rustup, the EDS development headers (ci/install-deps.sh)
# and addr2line (binutils) for symbol names in the reports. It installs the
# toolchain named by ASAN_TOOLCHAIN if missing. The default is a dated
# nightly, so a red run shows a bug and not a change in the nightly. A fixed
# toolchain also keeps the CI build cache valid from week to week.
# To move the pin, run this script with ASAN_TOOLCHAIN set to the new date.
# Change the default only when that run is green.
#
# Usage: ci/asan-check.sh [package...]
#   With no arguments, the script checks the packages in DEFAULT_PACKAGES.
#   With arguments, the script checks only the given packages, for example
#   jmap-backend-cal.

set -euo pipefail
cd "$(dirname "$0")/.."

toolchain=${ASAN_TOOLCHAIN:-nightly-2026-10-18}

DEFAULT_PACKAGES=(
    eds-sys
    jmap-mail
    evolution-jmap-ical
    jmap-config
    jmap-backend-core
    jmap-backend-book
    jmap-backend-cal
    jmap-backend-collection
)

if ! rustup run "$toolchain" rustc --version >/dev/null 2>&1; then
    rustup toolchain install "$toolchain" --profile minimal
fi

host=$(rustup run "$toolchain" rustc -vV | sed -n 's/^host: //p')

if [ "$#" -gt 0 ]; then
    packages=("$@")
else
    packages=("${DEFAULT_PACKAGES[@]}")
fi

package_args=()
for package in "${packages[@]}"; do
    package_args+=(-p "$package")
done

# The explicit --target keeps RUSTFLAGS away from build scripts and proc
# macros. They run on the host and must not link the sanitizer runtime.
# A separate target directory keeps the sanitizer build away from the
# normal build, which it would otherwise invalidate on each run.
export RUSTFLAGS="-Zsanitizer=address"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/build/asan-check-target}
export ASAN_OPTIONS="detect_leaks=0:allow_addr2line=1"

echo "== AddressSanitizer: ${packages[*]} =="
cd rust
cargo "+$toolchain" test --locked --target "$host" --no-fail-fast "${package_args[@]}"
echo "== no corruption found in ${packages[*]} =="
