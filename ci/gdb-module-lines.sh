#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Checks that gdb names the entry function, source file and line of each
# installed module. The package checks ci/deb-debug-symbols.sh and
# ci/rpm-debug-symbols.sh call it after they install the packages.
#
#   ci/gdb-module-lines.sh <module.so>...
#
# Needs gdb and python3. Prints LINE or NOLINE for each module and fails
# if one module has no source line.
set -euo pipefail

[[ $# -ge 1 ]] || {
	echo "usage: $0 <module.so>..." >&2
	exit 1
}

missing=0
for module in "$@"; do
	case "$(basename "${module}")" in
	libcameljmap.so) function=camel_provider_module_init ;;
	*) function=e_module_load ;;
	esac
	# Python loads the module and calls its entry function. gdb stops in it
	# and prints the backtrace, as it does for a crash in that function.
	# debuginfod stays off, so only the installed packages can give lines.
	trace="$(gdb -nx -batch \
		-ex "set debuginfod enabled off" \
		-ex "set breakpoint pending on" \
		-ex "break ${function}" \
		-ex run \
		-ex "bt 1" \
		-ex kill \
		--args python3 -c "import ctypes, sys; getattr(ctypes.CDLL(sys.argv[1]), sys.argv[2])(None)" \
		"${module}" "${function}" 2>&1)" || true
	frame="$(grep -m 1 '^#0 ' <<<"${trace}" || true)"
	if [[ "${frame}" =~ ${function}\ \(.*\)\ at\ [^\ ]+\.rs:[0-9]+$ ]]; then
		echo "LINE ${module}: ${frame}"
	else
		echo "NOLINE ${module}: ${frame:-no frame; gdb said: $(tail -n 3 <<<"${trace}")}"
		missing=$((missing + 1))
	fi
done

if [[ "${missing}" -ne 0 ]]; then
	echo "ci/gdb-module-lines.sh: gdb gives no source line in ${missing} of $# modules" >&2
	exit 1
fi
echo "ci/gdb-module-lines.sh: gdb names the function, file and line in all $# modules"
