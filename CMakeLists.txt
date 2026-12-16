# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later

cmake_minimum_required(VERSION 3.10)
cmake_policy(VERSION 3.10)

project(evolution-jmap C)

# debian/rules uses /usr. /usr/local would put the catalogues there too.
if(CMAKE_INSTALL_PREFIX_INITIALIZED_TO_DEFAULT)
	set(CMAKE_INSTALL_PREFIX "/usr" CACHE PATH "Default install prefix" FORCE)
endif()

# The Debian package name and the gettext domain of the Rust modules.
set(PACKAGE_NAME "evolution-jmap")
# Keep in step with rust/Cargo.toml and the release tag: CPack uses it.
set(VERSION "0.8.2~rc1")
# Nightly builds set the .deb version only. Everything else keeps VERSION.
# The modules also hold this version, see cmake/Rust.cmake.
set(DEB_VERSION_OVERRIDE "" CACHE STRING "Version of the .deb, if not VERSION")
if(DEB_VERSION_OVERRIDE)
	set(PACKAGE_DEB_VERSION "${DEB_VERSION_OVERRIDE}")
else()
	set(PACKAGE_DEB_VERSION "${VERSION}")
endif()
set(LANGUAGE_SUPPORT_DIRECTORY ${CMAKE_INSTALL_PREFIX}/share/locale)

set(ARCHIVE_BASE_NAME ${PACKAGE_NAME}-${VERSION})
set(ARCHIVE_FULL_NAME ${ARCHIVE_BASE_NAME}.tar.xz)

set(REQUIRE_EVOLUTION_VERSION 3.56.0)

enable_testing()

find_package(PkgConfig REQUIRED)

function(pkg_check_variable _output_name _pkg _name)
	execute_process(COMMAND ${PKG_CONFIG_EXECUTABLE} --variable=${_name} ${_pkg}
		OUTPUT_VARIABLE _pkg_result
		OUTPUT_STRIP_TRAILING_WHITESPACE)
	set("${_output_name}" "${_pkg_result}" CACHE STRING "pkg-config variable ${_name} of ${_pkg}")
endfunction()

pkg_check_modules(EVOLUTION_SHELL REQUIRED evolution-shell-3.0>=${REQUIRE_EVOLUTION_VERSION})
pkg_check_modules(EVOLUTION_MAIL REQUIRED evolution-mail-3.0>=${REQUIRE_EVOLUTION_VERSION})
pkg_check_modules(LIBECAL REQUIRED libecal-2.0>=${REQUIRE_EVOLUTION_VERSION})
# GTK3 release of GtkSourceView, for the Sieve editor. The module has no ".0".
pkg_check_modules(GTKSOURCEVIEW REQUIRED gtksourceview-4)

pkg_check_variable(EVOLUTION_MODULE_DIR evolution-shell-3.0 moduledir)

option(FORCE_INSTALL_PREFIX "Install the Evolution module under the install prefix" OFF)
if(FORCE_INSTALL_PREFIX)
	pkg_check_variable(evo_prefix evolution-shell-3.0 prefix)
	string(REGEX REPLACE "^${evo_prefix}" "${CMAKE_INSTALL_PREFIX}" EVOLUTION_MODULE_DIR "${EVOLUTION_MODULE_DIR}")
endif()

# The functional test clients are C.
include(CheckCCompilerFlag)
check_c_compiler_flag(-Wno-deprecated-declarations HAVE_NO_DEPRECATED_DECLARATIONS)
if(HAVE_NO_DEPRECATED_DECLARATIONS)
	set(CMAKE_C_FLAGS "${CMAKE_C_FLAGS} -Wno-deprecated-declarations")
endif()
# Reproducible builds: no absolute source paths in C objects.
set(CMAKE_C_FLAGS "${CMAKE_C_FLAGS} -ffile-prefix-map=${CMAKE_SOURCE_DIR}=/build")

# Without this, install() directories follow the umask (lintian non-standard-dir-perm).
set(CMAKE_INSTALL_DEFAULT_DIRECTORY_PERMISSIONS
	OWNER_READ OWNER_WRITE OWNER_EXECUTE
	GROUP_READ GROUP_EXECUTE
	WORLD_READ WORLD_EXECUTE)

include(cmake/Rust.cmake)
include(cmake/Backends.cmake)
include(cmake/Translations.cmake)
include(cmake/Functional.cmake)
include(cmake/Packaging.cmake)

# The unit tests of the Python helpers of the GUI scenarios, for example the
# transport counter of the relay. They need no display and no server.
find_program(PYTHON3_EXECUTABLE python3)
if(PYTHON3_EXECUTABLE)
	add_test(
		NAME gui-scenario-helpers
		COMMAND ${PYTHON3_EXECUTABLE} -m unittest discover
			-s "${CMAKE_SOURCE_DIR}/ci/gui-scenario" -p "test_*.py"
	)
	set_tests_properties(gui-scenario-helpers PROPERTIES
		ENVIRONMENT "PYTHONDONTWRITEBYTECODE=1")
	# The unit tests of the Python helpers of the CI jobs.
	add_test(
		NAME ci-helpers
		COMMAND ${PYTHON3_EXECUTABLE} -m unittest discover
			-s "${CMAKE_SOURCE_DIR}/ci" -p "test_*.py"
	)
	set_tests_properties(ci-helpers PROPERTIES
		ENVIRONMENT "PYTHONDONTWRITEBYTECODE=1")
endif()

# The source tarball of HEAD.
add_custom_target(
	dist
	COMMAND git archive --prefix=${ARCHIVE_BASE_NAME}/ HEAD | xz -z > ${CMAKE_BINARY_DIR}/${ARCHIVE_FULL_NAME}
	WORKING_DIRECTORY ${CMAKE_SOURCE_DIR}
)
