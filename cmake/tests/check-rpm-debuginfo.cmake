# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Checks the `-debuginfo` RPM that CPACK_RPM_DEBUGINFO_PACKAGE makes, next to
# the main RPM. Run with `cmake -P` after `cpack -G RPM`. The caller sets:
#
#   RPM_DIR        the directory that holds the RPMs cpack wrote
#   PACKAGE_NAME   the name of the main RPM
#   MODULES        '|'-separated absolute paths, inside the package, of the
#                  project's ELF modules (EXPECTED_PACKAGE_MODULES)
#
# A user's crash backtrace needs the debug info that this package has. The
# main package that every machine installs must stay stripped.

cmake_minimum_required(VERSION 3.14)

foreach(_var RPM_DIR PACKAGE_NAME MODULES)
	if(NOT DEFINED ${_var})
		message(FATAL_ERROR "-D${_var}= is required")
	endif()
endforeach()

find_program(RPM_EXECUTABLE rpm REQUIRED)
find_program(RPM2CPIO_EXECUTABLE rpm2cpio REQUIRED)
find_program(CPIO_EXECUTABLE cpio REQUIRED)
find_program(READELF_EXECUTABLE readelf REQUIRED)

function(rpm_query _package _format _out)
	execute_process(
		COMMAND ${RPM_EXECUTABLE} -qp --queryformat "${_format}" "${_package}"
		OUTPUT_VARIABLE _value
		ERROR_VARIABLE _query_error
		RESULT_VARIABLE _query_result
	)
	if(NOT _query_result EQUAL 0)
		message(FATAL_ERROR "rpm -qp --queryformat '${_format}' failed on ${_package} (${_query_result}):\n${_query_error}")
	endif()
	set(${_out} "${_value}" PARENT_SCOPE)
endfunction()

file(GLOB _rpms "${RPM_DIR}/*.rpm")
set(_main_rpms)
set(_debuginfo_rpms)
foreach(_rpm IN LISTS _rpms)
	rpm_query("${_rpm}" "%{NAME}" _name)
	if(_name STREQUAL "${PACKAGE_NAME}")
		list(APPEND _main_rpms "${_rpm}")
	elseif(_name STREQUAL "${PACKAGE_NAME}-debuginfo")
		list(APPEND _debuginfo_rpms "${_rpm}")
	endif()
endforeach()

list(LENGTH _main_rpms _main_count)
if(NOT _main_count EQUAL 1)
	message(FATAL_ERROR
		"expected exactly one ${PACKAGE_NAME} RPM in ${RPM_DIR}, found ${_main_count}: ${_rpms}")
endif()
list(GET _main_rpms 0 _main)

list(LENGTH _debuginfo_rpms _debuginfo_count)
if(NOT _debuginfo_count EQUAL 1)
	message(FATAL_ERROR
		"expected exactly one ${PACKAGE_NAME}-debuginfo RPM in ${RPM_DIR}, found ${_debuginfo_count}: ${_rpms}")
endif()
list(GET _debuginfo_rpms 0 _debuginfo)

# Debug info of a different build attaches wrong symbols to a crash. The
# build ID check below is the exact match; this check makes a mix-up visible
# by name.
rpm_query("${_main}" "%{VERSION}-%{RELEASE}.%{ARCH}" _main_evr)
rpm_query("${_debuginfo}" "%{VERSION}-%{RELEASE}.%{ARCH}" _debuginfo_evr)
if(NOT _main_evr STREQUAL _debuginfo_evr)
	message(FATAL_ERROR "the debuginfo RPM is ${_debuginfo_evr}, the main RPM is ${_main_evr}")
endif()

execute_process(
	COMMAND ${RPM_EXECUTABLE} -qlp "${_debuginfo}"
	OUTPUT_VARIABLE _debuginfo_contents
	RESULT_VARIABLE _result
)
if(NOT _result EQUAL 0)
	message(FATAL_ERROR "rpm -qlp failed on ${_debuginfo}")
endif()

set(_extract_dir "${RPM_DIR}/debuginfo-check")
file(REMOVE_RECURSE "${_extract_dir}")
file(MAKE_DIRECTORY "${_extract_dir}")
execute_process(
	COMMAND ${RPM2CPIO_EXECUTABLE} "${_main}"
	COMMAND ${CPIO_EXECUTABLE} -id --quiet
	WORKING_DIRECTORY "${_extract_dir}"
	RESULT_VARIABLE _result
)
if(NOT _result EQUAL 0)
	message(FATAL_ERROR "could not unpack ${_main}")
endif()

string(REPLACE "|" ";" _modules "${MODULES}")
foreach(_module IN LISTS _modules)
	set(_extracted "${_extract_dir}${_module}")
	if(NOT EXISTS "${_extracted}")
		message(FATAL_ERROR "${_main} has no ${_module}")
	endif()

	# The main package's copy is stripped. The debuginfo package has the debug info.
	execute_process(
		COMMAND ${READELF_EXECUTABLE} -S "${_extracted}"
		OUTPUT_VARIABLE _sections
		RESULT_VARIABLE _result
	)
	if(NOT _result EQUAL 0)
		message(FATAL_ERROR "readelf -S failed on the packaged ${_module}")
	endif()
	if(_sections MATCHES "\\.debug_info")
		message(FATAL_ERROR "the packaged ${_module} still has a .debug_info section")
	endif()

	# The debuginfo package must name this exact build of the module by its
	# GNU build ID, as gdb and debuginfod look it up.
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
	set(_debug_path "/usr/lib/debug/.build-id/${_build_id_dir}/${_build_id_rest}.debug")
	if(NOT _debuginfo_contents MATCHES "(^|\n)${_debug_path}(\n|$)")
		message(FATAL_ERROR
			"${_debuginfo} has no ${_debug_path}, the build ID of ${_module};\n"
			"its contents:\n${_debuginfo_contents}")
	endif()
endforeach()

file(REMOVE_RECURSE "${_extract_dir}")
file(SIZE "${_debuginfo}" _debuginfo_size)
get_filename_component(_debuginfo_name "${_debuginfo}" NAME)
message(STATUS "${_debuginfo_name}: ${_debuginfo_size} bytes, debug info for ${_modules}")
