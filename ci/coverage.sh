#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Line and branch coverage of the workspace, under `cargo llvm-cov`. This
# check does not gate the build. A coverage drop is a finding to act on,
# not a reason to fail CI.
#
# Branch coverage needs a nightly toolchain (COVERAGE_TOOLCHAIN, default
# `nightly`). The script installs it if missing, as ci/fuzz-build.sh does
# for its own nightly toolchain.
#
# Skips two kinds of crate:
# - the five `*-module` crates: cdylib glue with no tests of their own.
#   A lib test binary cannot link them. Their Evolution symbols resolve
#   only when EDS dlopens the finished cdylib.
# - jmap-functional: a different test harness drives it. CTest, not
#   `cargo test`, runs it over a private D-Bus session. See
#   docs/functional-tests.md.
#
# Usage: ci/coverage.sh [output-file]
#   With an argument, the merged text summary is also written there.

set -euo pipefail
# Resolve the output file against the caller's directory, before any cd.
summary_out=${1:+$(realpath -m -- "$1")}
cd "$(dirname "$0")/.."

have() { command -v "$1" >/dev/null 2>&1; }

cd rust

toolchain=${COVERAGE_TOOLCHAIN:-nightly}
if ! rustup run "$toolchain" rustc --version >/dev/null 2>&1; then
    rustup toolchain install "$toolchain" --profile minimal
fi
rustup component add llvm-tools --toolchain "$toolchain" >/dev/null

have cargo-llvm-cov || cargo install cargo-llvm-cov --locked

llvm_cov() {
    cargo "+$toolchain" llvm-cov --locked --branch "$@"
}

llvm_cov clean --workspace

echo "== default-members (no EDS headers needed) =="
llvm_cov --no-report

eds_headers=0
if pkg-config --exists evolution-shell-3.0 evolution-mail-3.0 libecal-2.0 2>/dev/null; then
    eds_headers=1
fi

if [ "$eds_headers" -eq 1 ]; then
    echo "== EDS-gated crates =="
    llvm_cov --no-report \
        -p eds-sys -p evo-sys -p jmap-backend-core \
        -p jmap-backend-book -p jmap-backend-cal -p jmap-mail \
        -p jmap-backend-collection -p jmap-config

    # jmap-ui builds GTK objects straight from its tests, and GTK is not
    # thread-safe: two threads that build one at the same time can
    # corrupt process-wide state. One thread, as cmake/Rust.cmake's
    # rust-test-jmap-ui test does.
    echo "== jmap-ui (single-threaded) =="
    llvm_cov --no-report -p jmap-ui -- --test-threads=1
else
    echo "-- EDS dev headers not available; skipping the EDS-gated crates --" >&2
fi

echo "== report =="
mkdir -p target/llvm-cov
llvm_cov report --lcov --output-path target/llvm-cov/coverage.lcov
if [ -n "$summary_out" ]; then
    llvm_cov report --summary-only | tee "$summary_out"
else
    llvm_cov report --summary-only
fi
