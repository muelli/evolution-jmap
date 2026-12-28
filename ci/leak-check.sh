#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script runs the test suites of the FFI crates under LeakSanitizer.
# GLib allocates with its own allocator, so a missing free on the C side is
# invisible to Rust and to every other test. LeakSanitizer intercepts malloc
# for the whole process and finds it.
# A test binary that leaks fails with exit code 23, and so does this script.
# It runs on a schedule, not on every push: it needs a nightly toolchain and
# a second build of each crate.
#
# This script needs rustup, the EDS development headers (ci/install-deps.sh)
# and addr2line (binutils) for symbol names in the reports. It installs the
# toolchain named by LEAK_TOOLCHAIN if missing. The default is a dated
# nightly, so a red run shows a leak and not a change in the nightly. A fixed
# toolchain also keeps the CI build cache valid from week to week.
# To move the pin, run this script with LEAK_TOOLCHAIN set to the new date.
# Change the default only when that run is green.
#
# Usage: ci/leak-check.sh [package...]
#   With no arguments, the script checks the packages in DEFAULT_PACKAGES.
#   With arguments, the script checks only the given packages, for example
#   jmap-mail.
#
# ci/lsan.supp holds the suppressions. An entry there is only for a report
# inside a library that this project cannot fix: a real leak of the library,
# or a false positive of LeakSanitizer. Never add an entry for an allocation
# that this project owns. A new entry needs the maintainer's approval.
# Before the tests, ci/suppression_check.py compares the version line of each
# entry with the installed library. After the tests, it lists the entries
# that matched nothing. Some reports do not come in every run, so that list
# is for information only. An entry with the line "each-run" must match in a
# run of all packages, else this script fails.

set -euo pipefail
cd "$(dirname "$0")/.."

toolchain=${LEAK_TOOLCHAIN:-nightly-2026-10-18}

DEFAULT_PACKAGES=(
    eds-sys
    jmap-mail
    jmap-ical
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
export RUSTFLAGS="-Zsanitizer=leak"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/build/leak-check-target}
export LSAN_OPTIONS="suppressions=$PWD/ci/lsan.supp:print_suppressions=1:allow_addr2line=1"

echo "== suppression versions =="
python3 ci/suppression_check.py versions ci/lsan.supp

mkdir -p build
log=$PWD/build/leak-check.log

echo "== LeakSanitizer: ${packages[*]} =="
status=0
(cd rust && cargo "+$toolchain" test --locked --target "$host" --no-fail-fast "${package_args[@]}") 2>&1 \
    | tee "$log" || status=$?
python3 ci/suppression_check.py unused ci/lsan.supp "$log"
if [ "$status" -ne 0 ]; then
    exit "$status"
fi
if [ "$#" -eq 0 ]; then
    python3 ci/suppression_check.py each-run ci/lsan.supp "$log"
fi
echo "== no leaks in ${packages[*]} =="
