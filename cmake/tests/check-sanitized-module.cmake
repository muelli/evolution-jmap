# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Checks that MODULE is built with AddressSanitizer. An instrumented module
# calls __asan_init from its constructor, and the host gives the symbol
# through the preloaded runtime. A build that ignores the sanitizer flags has
# no such reference, and a soak with it finds nothing.
#
#   cmake -DMODULE=<path> -P check-sanitized-module.cmake

find_program(NM_EXECUTABLE nm REQUIRED)
execute_process(
	COMMAND ${NM_EXECUTABLE} -D --undefined-only "${MODULE}"
	OUTPUT_VARIABLE _symbols
	ERROR_VARIABLE _error
	RESULT_VARIABLE _result
)
if(NOT _result EQUAL 0)
	message(FATAL_ERROR "nm failed on ${MODULE} (${_result}):\n${_error}")
endif()
if(NOT _symbols MATCHES "[ \t]U __asan_init\n")
	message(FATAL_ERROR "${MODULE} is not built with AddressSanitizer: it does not call __asan_init")
endif()
