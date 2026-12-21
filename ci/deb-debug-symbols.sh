#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Proves that a user's backtrace names our functions, source files and lines
# when only the main .deb and its -dbgsym package are installed.
#
#   ci/deb-debug-symbols.sh [--here] <main.deb> [<dbgsym.ddeb>]
#
# Without --here, the script runs itself in a clean Ubuntu 26.04 podman
# container. With --here, it installs into the current system; use this
# only as root in a throwaway container, for example a CI job container.
# Without the dbgsym package, the check must fail: that proves the lines
# come from the dbgsym package and not from the main package.
set -euo pipefail

image="docker.io/library/ubuntu@sha256:59ece4bf6b7ecc5850550e13c2703fd252715fa4b0108bddb402651f68274c4c"

fail() {
	echo "ci/deb-debug-symbols.sh: $*" >&2
	exit 1
}

here=0
if [[ "${1-}" == "--here" ]]; then
	here=1
	shift
fi
[[ $# -ge 1 && $# -le 2 ]] || fail "usage: $0 [--here] <main.deb> [<dbgsym.ddeb>]"

packages=()
for package in "$@"; do
	[[ -f "${package}" ]] || fail "no such file: ${package}"
	packages+=("$(cd "$(dirname "${package}")" && pwd)/$(basename "${package}")")
done

if [[ "${here}" -eq 0 ]]; then
	command -v podman >/dev/null 2>&1 || fail "podman is not installed; use --here in a throwaway container"
	script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
	mounts=(-v "${script}:/check.sh:ro,Z")
	inner=()
	for package in "${packages[@]}"; do
		mounts+=(-v "${package}:/packages/$(basename "${package}"):ro,Z")
		inner+=("/packages/$(basename "${package}")")
	done
	echo "ci/deb-debug-symbols.sh: running in podman image ${image}"
	exec podman run --rm "${mounts[@]}" "${image}" bash /check.sh --here "${inner[@]}"
fi

[[ "$(id -u)" -eq 0 ]] || fail "--here needs root, to install the packages"

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends gdb python3 "${packages[@]}" >/dev/null

package_name="$(dpkg-deb --field "${packages[0]}" Package)"
mapfile -t modules < <(dpkg -L "${package_name}" | grep '\.so$' | sort)
[[ "${#modules[@]}" -eq 5 ]] || fail "expected 5 modules in ${package_name}, found ${#modules[@]}: ${modules[*]}"

missing=0
for module in "${modules[@]}"; do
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

[[ "${missing}" -eq 0 ]] || fail "gdb gives no source line in ${missing} of ${#modules[@]} modules"
echo "ci/deb-debug-symbols.sh: gdb names the function, file and line in all ${#modules[@]} modules"
