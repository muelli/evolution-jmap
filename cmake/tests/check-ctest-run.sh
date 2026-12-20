#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# CI job logs are not public, but check-run annotations are. ci/ctest-run.sh
# runs ctest and writes one annotation per failed test, with the end of that
# test's output. This test runs it on a throwaway project with one passing
# test, one failing test and one failing test with very long output.
#
# Usage: check-ctest-run.sh <cmake> <ctest>
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../ci/ctest-run.sh"
cmake="$1"
ctest="$2"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cat >"$work/CMakeLists.txt" <<'EOF'
cmake_minimum_required(VERSION 3.20)
project(ctest_run_check NONE)
enable_testing()
add_test(NAME passes COMMAND sh -c "echo all fine")
add_test(NAME fails COMMAND sh -c "for i in $(seq 1 100); do echo line $i; done; echo '100% done'; exit 3")
add_test(NAME fails-long COMMAND sh -c "yes 'filler filler filler filler filler' | head -c 2000000; echo; echo 'the real reason'; exit 1")
EOF
"$cmake" -S "$work" -B "$work/build" >/dev/null

status=0
CTEST="$ctest" "$script" "$work/build" >"$work/out" 2>&1 || status=$?

fail() {
	echo "FAIL: $1" >&2
	cat "$work/out" >&2
	exit 1
}

[[ $status -ne 0 ]] || fail "a failed test must fail the script"
grep -q '^::error title=ctest test fails failed::' "$work/out" ||
	fail "no annotation for the failed test"
grep -q '^::error title=ctest test fails-long failed::' "$work/out" ||
	fail "no annotation for the failed test with long output"
grep -q '^::error title=ctest test passes' "$work/out" &&
	fail "an annotation for a test that passed"

fails="$(grep '^::error title=ctest test fails failed::' "$work/out")"
[[ "$fails" == *'line 99%0Aline 100%0A100%25 done'* ]] ||
	fail "the annotation does not end with the test's last lines, escaped"
[[ "$fails" != *'%0Aline 20%0A'* ]] ||
	fail "the annotation is not limited to the end of the output"

long="$(grep '^::error title=ctest test fails-long failed::' "$work/out")"
[[ "$long" == *'the real reason'* ]] ||
	fail "the annotation does not show the end of a long output"
(( ${#long} < 8000 )) || fail "the annotation is too long: ${#long} bytes"

echo "check-ctest-run.sh: all cases passed"
