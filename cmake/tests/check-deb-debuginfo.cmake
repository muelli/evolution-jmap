# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Checks the automatic `-dbgsym` package that CPACK_DEBIAN_DEBUGINFO_PACKAGE
# makes, alongside the main `.deb`. Run with `cmake -P`. The caller sets:
#
#   BUILD_DIR      the CMake build tree to package
#   STAGE_DIR      a scratch directory for cpack output
#   PACKAGE_NAME   the Debian package name the main package declares
#   MODULES        '|'-separated absolute paths, inside the package, of the
#                  project's ELF modules; the same paths
#                  EXPECTED_PACKAGE_FILES uses, not paths on this machine
#
# A user's crash backtrace needs the debug info this package carries, but the
# main package installed on every machine must not grow to carry it too.

cmake_minimum_required(VERSION 3.14)

foreach(_var BUILD_DIR STAGE_DIR PACKAGE_NAME MODULES)
	if(NOT DEFINED ${_var})
		message(FATAL_ERROR "-D${_var}= is required")
	endif()
endforeach()

find_program(CPACK_EXECUTABLE cpack REQUIRED)
find_program(DPKG_DEB_EXECUTABLE dpkg-deb REQUIRED)
find_program(READELF_EXECUTABLE readelf REQUIRED)

file(REMOVE_RECURSE "${STAGE_DIR}")
file(MAKE_DIRECTORY "${STAGE_DIR}")

execute_process(
	COMMAND ${CPACK_EXECUTABLE} -G DEB
		--config "${BUILD_DIR}/CPackConfig.cmake"
		-B "${STAGE_DIR}"
	WORKING_DIRECTORY "${BUILD_DIR}"
	RESULT_VARIABLE _result
	OUTPUT_VARIABLE _output
	ERROR_VARIABLE _error
)
if(NOT _result EQUAL 0)
	message(FATAL_ERROR "cpack -G DEB failed (${_result}):\n${_output}${_error}")
endif()

file(GLOB _debs "${STAGE_DIR}/*.deb")
list(LENGTH _debs _deb_count)
if(NOT _deb_count EQUAL 1)
	message(FATAL_ERROR
		"expected exactly one main .deb in ${STAGE_DIR}, found ${_deb_count}: ${_debs}")
endif()
list(GET _debs 0 _deb)

file(GLOB _ddebs "${STAGE_DIR}/*.ddeb")
list(LENGTH _ddebs _ddeb_count)
if(NOT _ddeb_count EQUAL 1)
	message(FATAL_ERROR
		"expected exactly one dbgsym .ddeb in ${STAGE_DIR}, found ${_ddeb_count}: ${_ddebs}\n"
		"cpack said:\n${_output}${_error}")
endif()
list(GET _ddebs 0 _ddeb)

function(deb_field _package _name _out)
	execute_process(
		COMMAND ${DPKG_DEB_EXECUTABLE} --field "${_package}" "${_name}"
		OUTPUT_VARIABLE _value
		OUTPUT_STRIP_TRAILING_WHITESPACE
		ERROR_VARIABLE _field_error
		RESULT_VARIABLE _field_result
	)
	if(NOT _field_result EQUAL 0)
		message(FATAL_ERROR "dpkg-deb --field ${_name} failed on ${_package} (${_field_result}):\n${_field_error}")
	endif()
	set(${_out} "${_value}" PARENT_SCOPE)
endfunction()

# The dbgsym package must declare itself as exactly that, and must need the
# main package it was built alongside: installing debug info for a different
# build of the modules would attach the wrong symbols to a crash.
deb_field("${_ddeb}" Package _ddeb_package)
if(NOT _ddeb_package STREQUAL "${PACKAGE_NAME}-dbgsym")
	message(FATAL_ERROR "dbgsym package declares Package: ${_ddeb_package}, expected ${PACKAGE_NAME}-dbgsym")
endif()
deb_field("${_ddeb}" Depends _ddeb_depends)
if(NOT _ddeb_depends MATCHES "${PACKAGE_NAME} \\(= ")
	message(FATAL_ERROR "dbgsym package Depends does not pin a main package build: ${_ddeb_depends}")
endif()

execute_process(
	COMMAND ${DPKG_DEB_EXECUTABLE} --contents "${_ddeb}"
	OUTPUT_VARIABLE _ddeb_contents
	RESULT_VARIABLE _result
)
if(NOT _result EQUAL 0)
	message(FATAL_ERROR "dpkg-deb --contents failed on ${_ddeb}")
endif()

set(_extract_dir "${STAGE_DIR}/extracted")
file(MAKE_DIRECTORY "${_extract_dir}")

string(REPLACE "|" ";" _modules "${MODULES}")
foreach(_module IN LISTS _modules)
	# The module is a path inside the package (an EXPECTED_PACKAGE_FILES
	# entry), not a path on this machine; pull the installed, packaged copy
	# out of the .deb to examine the bytes the package actually ships.
	get_filename_component(_module_name "${_module}" NAME)
	set(_extracted "${_extract_dir}/${_module_name}")
	execute_process(
		COMMAND ${DPKG_DEB_EXECUTABLE} --fsys-tarfile "${_deb}"
		COMMAND tar -xO ".${_module}"
		OUTPUT_FILE "${_extracted}"
		RESULT_VARIABLE _result
	)
	if(NOT _result EQUAL 0 OR NOT EXISTS "${_extracted}")
		message(FATAL_ERROR "could not extract ${_module} from ${_deb}")
	endif()

	# The main package's copy must be stripped, so the package does not grow
	# to carry what the dbgsym package already has.
	execute_process(
		COMMAND ${READELF_EXECUTABLE} -S "${_extracted}"
		OUTPUT_VARIABLE _sections
		RESULT_VARIABLE _result
	)
	if(NOT _result EQUAL 0)
		message(FATAL_ERROR "readelf -S failed on the packaged ${_module}")
	endif()
	if(_sections MATCHES "\\.debug_info")
		message(FATAL_ERROR "the packaged ${_module} still has a .debug_info section; cpack did not strip it")
	endif()

	# The dbgsym package must carry this exact module's build, named by its
	# GNU build ID, not just a debug file for some module.
	execute_process(
		COMMAND ${READELF_EXECUTABLE} -n "${_extracted}"
		OUTPUT_VARIABLE _notes
		RESULT_VARIABLE _result
	)
	if(NOT _result EQUAL 0)
		message(FATAL_ERROR "readelf -n failed on the packaged ${_module}")
	endif()
	if(NOT _notes MATCHES "Build ID: ([0-9a-f]+)")
		message(FATAL_ERROR "the packaged ${_module} has no GNU build ID note")
	endif()
	set(_build_id "${CMAKE_MATCH_1}")
	string(SUBSTRING "${_build_id}" 0 2 _build_id_dir)
	string(SUBSTRING "${_build_id}" 2 -1 _build_id_rest)
	set(_debug_path "./usr/lib/debug/.build-id/${_build_id_dir}/${_build_id_rest}.debug")

	if(NOT _ddeb_contents MATCHES "${_debug_path}")
		message(FATAL_ERROR
			"${_ddeb} has no ${_debug_path}, the build ID of ${_module};\n"
			"its contents:\n${_ddeb_contents}")
	endif()
endforeach()

file(SIZE "${_ddeb}" _ddeb_size)
get_filename_component(_ddeb_name "${_ddeb}" NAME)
message(STATUS "${_ddeb_name}: ${_ddeb_size} bytes, debug info for ${_modules}")
