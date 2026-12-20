#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Runs ctest in a build directory. For each failed test, it prints a GitHub
# Actions error annotation with the last lines of that test's output.
# Job logs need admin rights to read, but annotations are public.
# The annotation shows the end of the output, because cargo names the failed
# test there.
#
# Usage: ci/ctest-run.sh <build-dir> [ctest arguments...]
# Set CTEST to use a different ctest executable.
set -uo pipefail

[[ $# -ge 1 ]] || { echo "usage: ci/ctest-run.sh <build-dir> [ctest arguments...]" >&2; exit 2; }
build="$1"
shift

status=0
"${CTEST:-ctest}" --test-dir "$build" --output-on-failure "$@" || status=$?
[[ $status -eq 0 ]] && exit 0

failed="$build/Testing/Temporary/LastTestsFailed.log"
log="$build/Testing/Temporary/LastTest.log"
if [[ ! -f "$failed" || ! -f "$log" ]]; then
	echo "::error title=ctest failed::ctest exit status $status, no test log"
	exit "$status"
fi

# LastTestsFailed.log has one "<number>:<name>" line per failed test.
while IFS= read -r entry; do
	name="${entry#*:}"
	# Print the lines between "Output:" plus a dash line and "<end of output>".
	output="$(awk -v name="$name" '
		/^[0-9]+\/[0-9]+ Testing: / {
			current = $0
			sub(/^[0-9]+\/[0-9]+ Testing: /, "", current)
			state = (current == name) ? 1 : 0
			next
		}
		state == 1 && $0 == "Output:" { state = 2; next }
		state == 2 { state = 3; next }
		state == 3 && $0 == "<end of output>" { state = 0; next }
		state == 3 { print }
	' "$log" | tail -n 40)"
	# Keep the annotation short: GitHub cuts long ones.
	if (( ${#output} > 6000 )); then
		output="${output: -6000}"
	fi
	output="${output//'%'/%25}"
	output="${output//$'\r'/%0D}"
	output="${output//$'\n'/%0A}"
	echo "::error title=ctest test $name failed::$output"
done <"$failed"

exit "$status"
