#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# flatpak-builder splits no debug info for an extension. This script does it
# for the Flatpak manifest. It moves the debug info of each shared library
# under <prefix>/lib into <prefix>/lib/debug/.build-id/<xx>/<rest>.debug.
# The library keeps its symbol table and its GNU build ID, so a backtrace
# shows function names also without the debug files. gdb finds the debug
# file by the build ID when its debug-file-directory names <prefix>/lib/debug.
# A library without debug info stays as it is, so a second run changes
# nothing.
#
# Usage: split-debug.sh <prefix>
set -euo pipefail

[[ $# -eq 1 ]] || { echo "usage: split-debug.sh <prefix>" >&2; exit 1; }
prefix="$1"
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
		debug="${debug_root}/.build-id/${id:0:2}/${id:2}.debug"
		mkdir -p "$(dirname "${debug}")"
		objcopy --only-keep-debug --compress-debug-sections=zlib "${lib}" "${debug}"
		chmod 0644 "${debug}"
		objcopy --strip-debug "${lib}"
		echo "split-debug.sh: ${lib#"${prefix}"/} -> ${debug#"${prefix}"/}"
	done
