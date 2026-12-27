#!/bin/bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Builds evolution-data-server and Evolution from their master branches into
# a prefix, then runs ci/eds-matrix.sh against that prefix. Runs as root in a
# Fedora container (.github/workflows/eds-master.yml).

set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
prefix=/opt/gnome-master
src="${RUNNER_TEMP:-/tmp}/gnome-master-src"

dnf -y install dnf-plugins-core git gcc gcc-c++ clang-devel cmake ninja-build \
	pkgconf-pkg-config gtksourceview4-devel
dnf -y builddep evolution-data-server evolution

# Builds one GNOME module from master. $1: module name; the rest: CMake options.
build() {
	local module="$1"
	shift
	git clone --depth 1 "https://gitlab.gnome.org/GNOME/${module}.git" "${src}/${module}"
	echo "${module} master: $(git -C "${src}/${module}" rev-parse HEAD)"
	cmake -S "${src}/${module}" -B "${src}/${module}/_build" -G Ninja \
		-DCMAKE_BUILD_TYPE=Debug -DCMAKE_INSTALL_PREFIX="${prefix}" -DCMAKE_INSTALL_LIBDIR=lib \
		-DENABLE_GTK_DOC=OFF -DENABLE_INSTALLED_TESTS=OFF "$@"
	ninja -C "${src}/${module}/_build" install
}

build evolution-data-server \
	-DENABLE_TESTS=OFF -DENABLE_EXAMPLES=OFF -DENABLE_VALA_BINDINGS=OFF \
	-DENABLE_INTROSPECTION=OFF -DENABLE_GTK4=OFF -DENABLE_OAUTH2_WEBKITGTK4=OFF \
	-DWITH_PHONENUMBER=OFF -DWITH_LIBDB=OFF

# Evolution must link the EDS from master, not the one builddep installed.
rpm -e --nodeps evolution-data-server-devel

export PKG_CONFIG_PATH="${prefix}/lib/pkgconfig:${prefix}/share/pkgconfig"
export LD_LIBRARY_PATH="${prefix}/lib"
export PATH="${prefix}/bin:${PATH}"
# For the GSettings schemas of Evolution.
export XDG_DATA_DIRS="${prefix}/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"

build evolution \
	-DWITH_HELP=OFF -DENABLE_PST_IMPORT=OFF -DENABLE_YTNEF=OFF \
	-DENABLE_TEXT_HIGHLIGHT=OFF -DENABLE_MARKDOWN=OFF -DENABLE_WEATHER=OFF

echo "camel-1.2 $(pkg-config --modversion camel-1.2), evolution-shell-3.0 $(pkg-config --modversion evolution-shell-3.0)"
"${repo_root}/ci/eds-matrix.sh"
