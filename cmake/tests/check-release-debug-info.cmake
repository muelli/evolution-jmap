# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Checks a cdylib that `rust-build` produced, before `cmake --install` strips
# it for the package. The caller sets:
#
#   MODULE  absolute path of the built .so, straight from cargo's target dir
#
# A user's crash backtrace needs a function name and a line. Debug info
# gives that; a GNU build ID lets a debug package attach to the right build.

cmake_minimum_required(VERSION 3.14)

if(NOT DEFINED MODULE)
	message(FATAL_ERROR "-DMODULE= is required")
endif()

if(NOT EXISTS "${MODULE}")
	message(FATAL_ERROR "${MODULE} does not exist; run the rust-build target first")
endif()

find_program(READELF_EXECUTABLE readelf REQUIRED)

execute_process(
	COMMAND ${READELF_EXECUTABLE} -n "${MODULE}"
	OUTPUT_VARIABLE _notes
	RESULT_VARIABLE _result
)
if(NOT _result EQUAL 0)
	message(FATAL_ERROR "readelf -n failed on ${MODULE}")
endif()
if(NOT _notes MATCHES "NT_GNU_BUILD_ID")
	message(FATAL_ERROR "${MODULE} has no GNU build ID note")
endif()

execute_process(
	COMMAND ${READELF_EXECUTABLE} -S "${MODULE}"
	OUTPUT_VARIABLE _sections
	RESULT_VARIABLE _result
)
if(NOT _result EQUAL 0)
	message(FATAL_ERROR "readelf -S failed on ${MODULE}")
endif()
if(NOT _sections MATCHES "\\.debug_line")
	message(FATAL_ERROR "${MODULE} has no .debug_line section; its release build stripped debug info")
endif()

message(STATUS "${MODULE}: has a GNU build ID and a .debug_line section")
