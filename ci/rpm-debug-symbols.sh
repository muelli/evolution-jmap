#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Proves that a user's backtrace names our functions, source files and lines
# when only the main RPM and its -debuginfo RPM are installed.
#
#   ci/rpm-debug-symbols.sh [--here] <main.rpm> [<debuginfo.rpm>]
#
# Without --here, the script runs itself in a clean container of the Fedora
# image that ci/rpm.sh builds in. With --here, it installs into the current
# system; use this only as root in a throwaway container.
# Without the debuginfo RPM, the check must fail: that proves the lines
# come from the debuginfo RPM and not from the main RPM.
set -euo pipefail

image="docker.io/library/fedora@sha256:6c75d5bf57cb0fa5aa4b92c6a83c86c791644496d9ac230de7711f5b8ec3b898"

fail() {
	echo "ci/rpm-debug-symbols.sh: $*" >&2
	exit 1
}

here=0
if [[ "${1-}" == "--here" ]]; then
	here=1
	shift
fi
[[ $# -ge 1 && $# -le 2 ]] || fail "usage: $0 [--here] <main.rpm> [<debuginfo.rpm>]"

packages=()
for package in "$@"; do
	[[ -f "${package}" ]] || fail "no such file: ${package}"
	packages+=("$(cd "$(dirname "${package}")" && pwd)/$(basename "${package}")")
done

if [[ "${here}" -eq 0 ]]; then
	command -v podman >/dev/null 2>&1 || fail "podman is not installed; use --here in a throwaway container"
	script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
	mounts=(-v "${script}:/check.sh:ro,Z" -v "$(dirname "${script}")/gdb-module-lines.sh:/gdb-module-lines.sh:ro,Z")
	inner=()
	for package in "${packages[@]}"; do
		mounts+=(-v "${package}:/packages/$(basename "${package}"):ro,Z")
		inner+=("/packages/$(basename "${package}")")
	done
	echo "ci/rpm-debug-symbols.sh: running in podman image ${image}"
	exec podman run --rm "${mounts[@]}" "${image}" bash /check.sh --here "${inner[@]}"
fi

[[ "$(id -u)" -eq 0 ]] || fail "--here needs root, to install the packages"

# The packages are not signed: rpmbuild in CI does not sign them.
dnf install -y -q --setopt=install_weak_deps=False --nogpgcheck gdb python3 "${packages[@]}" >/dev/null

package_name="$(rpm -qp --queryformat '%{NAME}' "${packages[0]}")"
mapfile -t modules < <(rpm -ql "${package_name}" | grep '\.so$' | sort)
[[ "${#modules[@]}" -eq 5 ]] || fail "expected 5 modules in ${package_name}, found ${#modules[@]}: ${modules[*]}"

bash "$(dirname "${BASH_SOURCE[0]}")/gdb-module-lines.sh" "${modules[@]}"
