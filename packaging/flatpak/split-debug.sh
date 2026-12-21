#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# flatpak-builder splits no debug info for an extension. This script does it
# for the Flatpak manifest. It moves the debug info of each shared library
# under <prefix>/lib into <prefix>/lib/debug/.build-id/<xx>/<rest>.debug.
# The library keeps its symbol table and its GNU build ID, so a backtrace
# shows function names also without the debug files.
# flatpak-builder exports lib/debug as the .Debug extension, which the sandbox
# mounts at <debug-mount>. gdb does not search <debug-mount> by default. So
# each library gets a .gnu_debuglink and, beside it, a .debug/ link to its
# debug file in <debug-mount>. gdb follows that link with no settings.
# A library without debug info stays as it is, so a second run changes
# nothing.
#
# Usage: split-debug.sh <prefix> <debug-mount>
set -euo pipefail

[[ $# -eq 2 ]] || { echo "usage: split-debug.sh <prefix> <debug-mount>" >&2; exit 1; }
prefix="$1"
debug_mount="$2"
debug_root="${prefix}/lib/debug"

find "${prefix}/lib" -path "${debug_root}" -prune -o -type f -name '*.so*' -print0 |
	while IFS= read -r -d '' lib; do
		readelf -h "${lib}" >/dev/null 2>&1 || continue
		readelf -S -W "${lib}" | grep -q ' \.debug_info ' || continue
		id="$(readelf -n "${lib}" | sed -n 's/^ *Build ID: *//p')"
		if [[ -z "${id}" ]]; then
			echo "split-debug.sh: ${lib} has no GNU build ID" >&2
			exit 1
		fi
		rel=".build-id/${id:0:2}/${id:2}.debug"
		debug="${debug_root}/${rel}"
		mkdir -p "$(dirname "${debug}")"
		objcopy --only-keep-debug --compress-debug-sections=zlib "${lib}" "${debug}"
		chmod 0644 "${debug}"
		objcopy --strip-debug --add-gnu-debuglink="${debug}" "${lib}"
		mkdir -p "$(dirname "${lib}")/.debug"
		ln -sfn "${debug_mount}/${rel}" "$(dirname "${lib}")/.debug/${id:2}.debug"
		echo "split-debug.sh: ${lib#"${prefix}"/} -> ${debug#"${prefix}"/}"
	done
