#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script builds the Flatpak extension org.gnome.Evolution.Extension.evolution-jmap.
# It builds the extension from source against Flathub's org.gnome.Evolution.
# It then checks the extension inside the Evolution sandbox.
# The check confirms that every JMAP module is in the extension tree.
# The check also confirms that every library the extension links resolves
# against the app's own EDS and Evolution.
# A module built against the wrong ABI does not load in the sandbox, because
# SONAMEs differ between EDS releases.
# A missing library therefore counts as a check failure.
#
# This script works on a bare machine with flatpak and flatpak-builder
# installed.
# Everything downloads into a private Flatpak installation under
# build-flatpak/.
# The user's own Flatpak installation is never changed.
# The first run downloads the GNOME SDK and two SDK extensions, several GB
# in total.
# The first run also builds the whole Rust workspace.
# Expect the first run to take a long time.
#
# The check then confirms that each module ships without its debug info,
# and that gdb in the sandbox names a source line in each module once the
# .Debug extension is installed.
#
# Usage: ci/flatpak.sh            builds, installs into the private
#                                 installation, and checks
#        ci/flatpak.sh --check    only checks what the last build installed
#        ci/flatpak.sh --list     only prints the files that the check expects

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/.." && pwd)"
work_dir="${repo_root}/build-flatpak"
app_id="org.gnome.Evolution"
ext_id="org.gnome.Evolution.Extension.evolution-jmap"
# A ref allows no dash before its last part, so flatpak-builder names the
# debug extension with an underscore.
debug_id="org.gnome.Evolution.Extension.evolution_jmap.Debug"
manifest_rel="packaging/flatpak/${ext_id}.from-source.yml"
flathub_url="https://dl.flathub.org/repo/flathub.flatpakrepo"

# This sets a private user installation, unless the caller already set
# FLATPAK_USER_DIR.
export FLATPAK_USER_DIR="${FLATPAK_USER_DIR:-${work_dir}/installation}"

# Each entry lists a file's path relative to the extension's prefix.
# Keep this list in step with the install commands in the from-source
# manifest. cmake/tests/check-flatpak-content.sh compares the two.
licenses="share/licenses/${ext_id}/evolution-jmap"
expected_files=(
	lib/evolution-data-server/addressbook-backends/libebookbackendjmap.so
	lib/evolution-data-server/calendar-backends/libecalbackendjmap.so
	lib/evolution-data-server/camel-providers/libcameljmap.so
	lib/evolution-data-server/camel-providers/libcameljmap.urls
	lib/evolution-data-server/registry-modules/module-jmap-backend.so
	lib/evolution/modules/module-jmap-configuration.so
	share/gtksourceview-4/language-specs/sieve.lang
	"${licenses}/AGPL-3.0-or-later.txt"
	"${licenses}/copyright"
	"${licenses}/third-party-notices"
	share/metainfo/org.gnome.Evolution.Extension.evolution-jmap.metainfo.xml
)
# One catalogue for each language.
for lang in $(sed 's/#.*//' "${repo_root}/po/LINGUAS"); do
	expected_files+=("share/locale/${lang}/LC_MESSAGES/evolution-jmap.mo")
done

fail() {
	echo "ci/flatpak.sh: $*" >&2
	exit 1
}

if [[ "${1-}" == --list ]]; then
	printf '%s\n' "${expected_files[@]}"
	exit 0
fi

for tool in flatpak flatpak-builder; do
	command -v "${tool}" >/dev/null 2>&1 || fail "missing required tool: ${tool}"
done

build() {
	command -v cargo >/dev/null 2>&1 || fail "missing required tool: cargo"
	command -v git >/dev/null 2>&1 || fail "missing required tool: git"

	flatpak remote-add --user --if-not-exists flathub "${flathub_url}"
	# The extension's "runtime" is the Evolution app itself.
	# The app's /app directory holds the EDS and Evolution headers and
	# pkg-config files the build needs.
	flatpak install --user --noninteractive --or-update flathub "app/${app_id}/$(uname -m)/stable"

	# The extension must build with the SDK of the Evolution it loads into.
	local app_sdk manifest_sdk
	app_sdk=$(flatpak info --user -m "${app_id}" | sed -n 's|^sdk=\([^/]*\)/[^/]*/\(.*\)$|\1//\2|p')
	manifest_sdk=$(sed -n 's/^sdk: *//p' "${repo_root}/${manifest_rel}")
	[[ "${app_sdk}" == "${manifest_sdk}" ]] ||
		fail "the manifest builds with ${manifest_sdk}, but ${app_id} uses ${app_sdk}"

	# This step stages a clean copy of the tree.
	# The manifest's dir source copies this entire staged copy into the
	# sandbox.
	# A developer's checkout can carry several GB of build trees.
	# The staged copy has every tracked file, plus every untracked file git
	# does not ignore.
	local stage="${work_dir}/src"
	rm -rf "${stage}"
	mkdir -p "${stage}"
	# The --ignore-failed-read flag skips a tracked file that was deleted in
	# the work tree.
	(cd "${repo_root}" && git ls-files -z --cached --others --exclude-standard |
		tar --null --ignore-failed-read -T - -cf -) | tar -xf - -C "${stage}"
	[[ -f "${stage}/${manifest_rel}" ]] || fail "staging the source tree failed"

	# The stage has no .git, so jmap-backend-core's build.rs cannot read the
	# commit itself. Read it here, in the real checkout, and let the
	# manifest's build commands pass it to cmake.
	"${script_dir}/flatpak-commit.sh" "${repo_root}" >"${stage}/.flatpak-commit"

	# The sandbox has no network access.
	# This step hands cargo every crate up front, before the sandbox build
	# runs.
	# The manifest's cargo config points crates.io at this vendor directory.
	cargo vendor --quiet --locked --versioned-dirs \
		--manifest-path "${stage}/rust/Cargo.toml" \
		"${stage}/packaging/flatpak/vendor" >/dev/null

	flatpak-builder --user --install --force-clean --disable-rofiles-fuse \
		--install-deps-from=flathub \
		--state-dir "${work_dir}/state" \
		"${work_dir}/build" "${stage}/${manifest_rel}"
}

check() {
	flatpak info --user "${ext_id}" >/dev/null 2>&1 ||
		fail "${ext_id} is not installed in ${FLATPAK_USER_DIR}"

	# This command runs inside the Evolution sandbox, where the extension is
	# mounted.
	# It prints "MISSING <path>" for a missing file.
	# It prints "LDD <path>: <line>" for every unresolved library ldd finds.
	local prefix="/app/evolution/extensions/evolution-jmap"
	local report
	report="$(flatpak run --user --command=sh "${app_id}" -c '
		prefix="$1"
		shift
		for rel in "$@"; do
			path="${prefix}/${rel}"
			if [ ! -f "${path}" ]; then
				echo "MISSING ${rel}"
				continue
			fi
			case "${rel}" in
			*.so)
				ldd "${path}" 2>&1 | grep -F "not found" |
					sed "s|^|LDD ${rel}: |"
				;;
			esac
		done
		# The modules load this library at run time, so ldd does not name it.
		ls /usr/lib/*/libgnutls.so.30 /app/lib/libgnutls.so.30 2>/dev/null |
			grep -q . || echo "MISSING libgnutls.so.30"
		echo DONE
	' sh "${prefix}" "${expected_files[@]}")" ||
		fail "could not run a shell inside the ${app_id} sandbox"

	# A shell that dies early prints nothing. That case must not count as a
	# pass.
	grep -qx DONE <<<"${report}" || fail "the sandbox check did not finish: ${report}"
	if grep -v -x DONE <<<"${report}" | grep -q .; then
		grep -v -x DONE <<<"${report}" >&2
		fail "the extension payload is incomplete or links libraries the sandbox does not have"
	fi
	echo "ci/flatpak.sh: all ${#expected_files[@]} files present, every library resolves in the ${app_id} sandbox"
	check_debug
}

# Each entry is a module and a function it exports.
# gdb must give a source line for that function.
debug_probes=(
	lib/evolution-data-server/addressbook-backends/libebookbackendjmap.so:e_module_load
	lib/evolution-data-server/calendar-backends/libecalbackendjmap.so:e_module_load
	lib/evolution-data-server/camel-providers/libcameljmap.so:camel_provider_module_init
	lib/evolution-data-server/registry-modules/module-jmap-backend.so:e_module_load
	lib/evolution/modules/module-jmap-configuration.so:e_module_load
)

check_debug() {
	flatpak info --user "${debug_id}" >/dev/null 2>&1 ||
		fail "${debug_id} is not installed in ${FLATPAK_USER_DIR}"

	# The --devel flag runs the sandbox with the SDK, which has gdb and
	# readelf.
	# It prints "DEBUGINFO <path>" for a module that still has its debug
	# info, and "NOLINE <path>" when gdb finds no source line.
	local prefix="/app/evolution/extensions/evolution-jmap"
	local report
	report="$(flatpak run --user --devel --command=sh "${app_id}" -c '
		prefix="$1"
		shift
		for probe in "$@"; do
			path="${prefix}/${probe%%:*}"
			if readelf -S -W "${path}" | grep -q " \.debug_info "; then
				echo "DEBUGINFO ${probe%%:*}"
			fi
			line="$(gdb -nx -batch -ex "set debuginfod enabled off" \
				-ex "file ${path}" -ex "info line ${probe#*:}" 2>&1)"
			case "${line}" in
			*"Line "*" of \""*) ;;
			*) echo "NOLINE ${probe%%:*}: $(printf "%s\n" "${line}" | tail -n 1)" ;;
			esac
		done
		echo DONE
	' sh "${prefix}" "${debug_probes[@]}")" ||
		fail "could not run gdb inside the ${app_id} sandbox"

	grep -qx DONE <<<"${report}" || fail "the debug check did not finish: ${report}"
	if grep -v -x DONE <<<"${report}" | grep -q .; then
		grep -v -x DONE <<<"${report}" >&2
		fail "a module keeps its debug info, or gdb cannot name its source lines"
	fi
	echo "ci/flatpak.sh: gdb names source lines in all ${#debug_probes[@]} modules through ${debug_id}"
}

case "${1-}" in
"") build; check ;;
--check) check ;;
*) fail "unknown argument: $1 (expected nothing, --check or --list)" ;;
esac
