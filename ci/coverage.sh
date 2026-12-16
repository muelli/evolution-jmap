#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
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
#   docs/functional-tests.md. The functional leg below runs it.
#
# The functional leg counts the module glue that only a real EDS daemon
# reaches. It builds the modules with the same instrumentation as the unit
# tests and points CTest at them. Each daemon writes its counters at exit.
# The leg needs the EDS runtime, dbus-run-session and gnome-keyring
# (ci/install-deps-functional.sh). Without them, the script skips the leg.
#
# Usage: ci/coverage.sh [output-file]
#   With an argument, the merged text summary is also written there.

set -euo pipefail
# Resolve the output file against the caller's directory, before any cd.
summary_out=${1:+$(realpath -m -- "$1")}
cd "$(dirname "$0")/.."

have() { command -v "$1" >/dev/null 2>&1; }

SUDO=""
[ "$(id -u)" -eq 0 ] || SUDO="sudo"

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
    #
    # Most of its tests skip without a display (`gtk_init_check` fails), so
    # this job starts one of its own when none is set. One test also needs
    # `sieve.lang` where GtkSourceView looks for it: the package build
    # installs that file (cmake/Backends.cmake), this script instead points
    # `XDG_DATA_DIRS` at a scratch copy.
    #
    # A sandbox with no root cannot install Xvfb. GTK's own broadway GDK
    # backend needs no new package on a host with GTK already installed, so
    # this job falls back to it instead of failing outright.
    xvfb_pid=""
    broadwayd_pid=""
    cleanup_display() {
        [ -z "$xvfb_pid" ] || kill "$xvfb_pid" 2>/dev/null || true
        [ -z "$broadwayd_pid" ] || kill "$broadwayd_pid" 2>/dev/null || true
    }
    trap cleanup_display EXIT
    if [ -z "${DISPLAY:-}" ] && [ -z "${GDK_BACKEND:-}" ]; then
        if have Xvfb || { $SUDO apt-get update -q && $SUDO apt-get install -y --no-install-recommends xvfb; }; then
            Xvfb :97 -screen 0 1280x1024x24 >/dev/null 2>&1 &
            xvfb_pid=$!
            export DISPLAY=:97
            sleep 1
        elif have broadwayd; then
            echo "-- no root to install Xvfb; using the broadway GDK backend instead --" >&2
            broadwayd :97 >/dev/null 2>&1 &
            broadwayd_pid=$!
            export GDK_BACKEND=broadway
            export BROADWAY_DISPLAY=:97
            sleep 1
        else
            echo "-- no virtual display available; jmap-ui tests needing one will skip --" >&2
        fi
    fi
    sieve_lang_dir="$PWD/target/coverage-sieve-lang"
    mkdir -p "$sieve_lang_dir/gtksourceview-4/language-specs"
    cp crates/jmap-ui/sieve.lang "$sieve_lang_dir/gtksourceview-4/language-specs/"

    echo "== jmap-ui (single-threaded, under a display) =="
    XDG_DATA_DIRS="$sieve_lang_dir:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}" \
        llvm_cov --no-report -p jmap-ui -- --test-threads=1
else
    echo "-- EDS dev headers not available; skipping the EDS-gated crates --" >&2
fi

if [ "$eds_headers" -eq 1 ] && have dbus-run-session && have gnome-keyring-daemon && have cmake && have ninja; then
    echo "== jmap-functional (CTest, real EDS daemons) =="
    functional_build="$PWD/target/coverage-functional"
    # A subshell: the environment of show-env must not reach the report.
    (
        eval "$(cargo "+$toolchain" llvm-cov show-env --branch --sh)"
        # show-env names the plain target directory. The unit test legs
        # above use the llvm-cov one, so put the modules and the counters
        # there too. `cargo llvm-cov report` then finds them all.
        unset CARGO_LLVM_COV_TARGET_DIR CARGO_LLVM_COV_BUILD_DIR
        export CARGO_TARGET_DIR="$PWD/target/llvm-cov-target"
        export LLVM_PROFILE_FILE="$CARGO_TARGET_DIR/functional-%p-%m.profraw"
        # CTest runs plain `cargo`, which must use the same toolchain.
        export RUSTUP_TOOLCHAIN="$toolchain"

        cargo build --locked -p jmap-backend-book-module -p jmap-backend-cal-module \
            -p jmap-backend-collection-module -p jmap-config-module -p jmap-mail

        cmake -S .. -B "$functional_build" -G Ninja -DENABLE_FUNCTIONAL_TESTS=ON
        # Build only the C clients: the `all` target also does a release
        # build of the whole workspace, with no instrumentation.
        mapfile -t clients < <(ninja -C "$functional_build" -t targets all |
            grep -o '^functional-[a-z0-9-]*-client' | sort -u)
        ninja -C "$functional_build" "${clients[@]}"
        # CTest gives each test the module paths under
        # `<build>/cargo-target/release`. Point that at the instrumented
        # debug modules.
        rm -rf "$functional_build/cargo-target"
        mkdir -p "$functional_build/cargo-target"
        ln -s "$CARGO_TARGET_DIR/debug" "$functional_build/cargo-target/release"

        # A failed test still gives counters. The report is the point here,
        # and ci/functional.sh is the gate for these tests.
        if ! ctest --test-dir "$functional_build" -L functional --output-on-failure; then
            echo "-- some functional tests failed; their counters still count --" >&2
        fi
    )
else
    echo "-- EDS runtime, dbus-run-session or gnome-keyring not available; skipping jmap-functional --" >&2
fi

echo "== report =="
mkdir -p target/llvm-cov
llvm_cov report --lcov --output-path target/llvm-cov/coverage.lcov
if [ -n "$summary_out" ]; then
    llvm_cov report --summary-only | tee "$summary_out"
else
    llvm_cov report --summary-only
fi
