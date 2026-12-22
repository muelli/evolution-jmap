# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Cargo integration: reproducible-build settings, test registration, and
# `add_cargo_cdylib()`. That function is the install rule for the backend
# modules that EDS and Camel dlopen from their module directories.

find_program(CARGO_EXECUTABLE cargo REQUIRED)

set(CARGO_TARGET_DIR "${CMAKE_BINARY_DIR}/cargo-target")
# The release output of cargo. A sanitizer build moves it, see below.
set(CARGO_OUTPUT_DIR "${CARGO_TARGET_DIR}/release")

# Reproducible builds: a fixed timestamp from the environment or the last
# commit. The binaries get remapped source and cargo paths.
#
# SOURCE_DATE_EPOCH must be a valid integer or not set. clang stops with an
# error on an incorrect value, which bindgen shows only as "libclang error".
# This occurred in CI: git refuses checkouts with a different owner, and the
# variable was then empty.
if(DEFINED ENV{SOURCE_DATE_EPOCH} AND NOT "$ENV{SOURCE_DATE_EPOCH}" STREQUAL "")
	set(SOURCE_DATE_EPOCH "$ENV{SOURCE_DATE_EPOCH}")
else()
	execute_process(
		COMMAND git -C "${CMAKE_SOURCE_DIR}" log -1 --format=%ct
		OUTPUT_VARIABLE SOURCE_DATE_EPOCH
		OUTPUT_STRIP_TRAILING_WHITESPACE
		ERROR_QUIET
	)
endif()

# EVOLUTION_JMAP_LOCALEDIR: the directory where the modules find their
# translation catalogues.
#
# The build.rs of jmap-backend-core puts this value into the binaries. A
# dlopened module cannot find its install location, and the gettext default
# (/usr/share/locale) is correct only for the /usr prefix. The test commands
# below intentionally do not get this variable. A test binary has no install
# location, and without the variable build.rs uses /usr/share/locale, the
# same as gettext.
# EVOLUTION_JMAP_VERSION: the package version that jmap-backend-core's
# build.rs puts in the version string of each module, with the git commit.
set(_rustflags "--remap-path-prefix=${CMAKE_SOURCE_DIR}=/build --remap-path-prefix=$ENV{HOME}/.cargo=/cargo")

# EVOLUTION_JMAP_SANITIZER=address builds the workspace with AddressSanitizer,
# for a soak run (ci/soak.sh). Never package such a build. The host process
# must preload an ASan runtime, for example the libasan.so.8 of GCC: see
# GUI_SCENARIO_ASAN in ci/gui-scenario/run.sh. The sanitizer needs a nightly
# toolchain, the same pin as ci/asan-check.sh by default.
set(EVOLUTION_JMAP_SANITIZER "" CACHE STRING
	"Sanitizer for the Rust code: empty (none) or address")
set(EVOLUTION_JMAP_SANITIZER_TOOLCHAIN "nightly-2026-10-18" CACHE STRING
	"rustup toolchain for EVOLUTION_JMAP_SANITIZER")
set(_cargo_target_args)
if(EVOLUTION_JMAP_SANITIZER STREQUAL "address")
	find_program(RUSTUP_EXECUTABLE rustup REQUIRED)
	execute_process(
		COMMAND ${RUSTUP_EXECUTABLE} run ${EVOLUTION_JMAP_SANITIZER_TOOLCHAIN} rustc -vV
		OUTPUT_VARIABLE _rustc_version
		RESULT_VARIABLE _result
		ERROR_VARIABLE _error
	)
	if(NOT _result EQUAL 0 OR NOT _rustc_version MATCHES "\nhost: ([^\n]+)")
		message(FATAL_ERROR
			"EVOLUTION_JMAP_SANITIZER needs the rustup toolchain "
			"${EVOLUTION_JMAP_SANITIZER_TOOLCHAIN}: rustup toolchain install "
			"${EVOLUTION_JMAP_SANITIZER_TOOLCHAIN}\n${_error}")
	endif()
	set(_rust_host "${CMAKE_MATCH_1}")
	string(APPEND _rustflags " -Zsanitizer=address")
	# An explicit --target keeps RUSTFLAGS away from build scripts and proc
	# macros. rustc loads a proc macro, and rustc has no ASan runtime.
	list(APPEND _cargo_target_args --target "${_rust_host}")
	set(CARGO_OUTPUT_DIR "${CARGO_TARGET_DIR}/${_rust_host}/release")
elseif(EVOLUTION_JMAP_SANITIZER)
	message(FATAL_ERROR
		"EVOLUTION_JMAP_SANITIZER is '${EVOLUTION_JMAP_SANITIZER}'; use address or leave it empty")
endif()

set(CARGO_ENV
	"CARGO_INCREMENTAL=0"
	"EVOLUTION_JMAP_VERSION=${PACKAGE_DEB_VERSION}"
	"EVOLUTION_JMAP_LOCALEDIR=${LANGUAGE_SUPPORT_DIRECTORY}"
	"RUSTFLAGS=${_rustflags}"
)
if(EVOLUTION_JMAP_SANITIZER)
	list(APPEND CARGO_ENV "RUSTUP_TOOLCHAIN=${EVOLUTION_JMAP_SANITIZER_TOOLCHAIN}")
endif()

# A build from a tree with no .git (the Flatpak extension, see
# ci/flatpak.sh) has no commit for build.rs to read itself. This cache
# variable lets the caller give it one.
set(EVOLUTION_JMAP_COMMIT "" CACHE STRING
	"Git commit for the module version string, for a source tree with no .git")
if(EVOLUTION_JMAP_COMMIT)
	list(APPEND CARGO_ENV "EVOLUTION_JMAP_COMMIT=${EVOLUTION_JMAP_COMMIT}")
endif()

find_program(SCCACHE_EXECUTABLE sccache)
if(SCCACHE_EXECUTABLE)
	list(APPEND CARGO_ENV "RUSTC_WRAPPER=${SCCACHE_EXECUTABLE}")
endif()

if(SOURCE_DATE_EPOCH MATCHES "^[0-9]+$")
	list(APPEND CARGO_ENV "SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH}")
else()
	message(WARNING
		"SOURCE_DATE_EPOCH unavailable (not exported, and git gave no commit "
		"timestamp) — the build will work but will not be reproducible")
endif()

# Build all workspace members. This target is part of ALL because the cdylibs that
# add_cargo_cdylib() installs are files, not CMake targets. No other target
# builds them, and `cmake --install` would find nothing to copy.
add_custom_target(rust-build ALL
	COMMAND ${CMAKE_COMMAND} -E env ${CARGO_ENV}
		${CARGO_EXECUTABLE} build --workspace --locked --release
		--target-dir "${CARGO_TARGET_DIR}" ${_cargo_target_args}
	WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/rust"
	COMMENT "cargo build --workspace --release"
	VERBATIM
)

# Run the Rust tests through CTest (`ctest` or `make test`).
add_test(
	NAME rust-test
	COMMAND ${CARGO_EXECUTABLE} test --locked
	WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/rust"
)
set(_test_env "CARGO_INCREMENTAL=0")
if(SCCACHE_EXECUTABLE)
	list(APPEND _test_env "RUSTC_WRAPPER=${SCCACHE_EXECUTABLE}")
endif()
set_tests_properties(rust-test PROPERTIES ENVIRONMENT "${_test_env}")

# These crates are not in the workspace default-members because they need the
# EDS/Evolution development headers, so plain `cargo test` skips them. CMake
# has already found the headers, so run them here. This is the only test that
# runs the g_type_query layout checks in eds-sys and evo-sys.
#
# jmap-ui is not in this list: see rust-test-jmap-ui below.
add_test(
	NAME rust-test-eds
	COMMAND ${CARGO_EXECUTABLE} test --locked -p eds-sys -p evo-sys
		-p jmap-backend-core
		-p jmap-backend-book -p jmap-backend-cal -p jmap-mail
		-p jmap-backend-collection -p jmap-config
	WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/rust"
)
set_tests_properties(rust-test-eds PROPERTIES ENVIRONMENT "${_test_env}")

# jmap-ui builds many GTK objects (text buffers, widgets, types) straight from
# its test functions, and the default test harness gives every test its own
# thread. GTK is not thread-safe: two threads that build a GTK object at the
# same time can corrupt process-wide GTK state and crash. Run this crate's
# tests one at a time so only one thread ever touches GTK.
add_test(
	NAME rust-test-jmap-ui
	COMMAND ${CARGO_EXECUTABLE} test --locked -p jmap-ui -- --test-threads=1
	WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/rust"
)
set_tests_properties(rust-test-jmap-ui PROPERTIES ENVIRONMENT "${_test_env}")

# Plain `cargo clippy` lints only the default members. This test lints the
# full workspace, so the crates that need EDS also get the -D warnings check.
add_test(
	NAME rust-clippy-workspace
	COMMAND ${CARGO_EXECUTABLE} clippy --workspace --all-targets --locked
		-- -D warnings
	WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/rust"
)
set_tests_properties(rust-clippy-workspace PROPERTIES ENVIRONMENT "${_test_env}")

# Install a cdylib from `rust-build` as a loadable module of a host. EDS
# names its address book backends libebookbackend<name>.so and finds them in
# one directory. Camel has its own convention. cargo knows neither.
# The function also registers a CTest that stages the install and checks that
# the module is loadable. An install rule that silently copies nothing looks
# the same as one that works.
#
#   add_cargo_cdylib(<cargo-lib-name>
#       OUTPUT_NAME <installed file name>
#       DESTINATION <absolute directory>
#       COMPONENT   <install component>
#       SYMBOLS     <entry point> ...
#       [DATA <file> ...]
#       [VERIFY_DESTINATION_FROM <pkg-config module> <variable>])
#
# DATA gives files that go next to the module; the test checks that they are
# installed. Camel's `.urls` file is one, and it is necessary: Camel reads it
# to decide whether to dlopen the module. Without it, Camel never loads the
# provider.
function(add_cargo_cdylib _lib_name)
	cmake_parse_arguments(_arg "" "OUTPUT_NAME;DESTINATION;COMPONENT" "SYMBOLS;DATA;VERIFY_DESTINATION_FROM" ${ARGN})

	foreach(_required OUTPUT_NAME DESTINATION COMPONENT SYMBOLS)
		if(NOT _arg_${_required})
			message(FATAL_ERROR "add_cargo_cdylib(${_lib_name}): ${_required} is required and must not be empty")
		endif()
	endforeach()
	# The destinations come from pkg_check_variable(), which gives an empty
	# string for a missing variable. The install would then silently go into
	# the prefix root.
	if(NOT IS_ABSOLUTE "${_arg_DESTINATION}")
		message(FATAL_ERROR "add_cargo_cdylib(${_lib_name}): DESTINATION '${_arg_DESTINATION}' is not an absolute path")
	endif()

	# PROGRAMS, not FILES: a shared module needs mode 0755.
	install(PROGRAMS "${CARGO_OUTPUT_DIR}/lib${_lib_name}.so"
		DESTINATION "${_arg_DESTINATION}"
		RENAME "${_arg_OUTPUT_NAME}"
		COMPONENT "${_arg_COMPONENT}"
	)

	# Strip only for `cmake --install --strip` and for CPACK_STRIP_FILES.
	# The packages keep the debug info: CPACK_DEBIAN_DEBUGINFO_PACKAGE and the
	# RPM's %debug_package move it into a debug package and strip the module.
	# CMake's STRIP option applies only to `install(TARGETS ...)`, not to
	# `install(PROGRAMS ...)`, so this install(CODE) block strips the file.
	install(CODE
		"if(CMAKE_INSTALL_DO_STRIP)\n\texecute_process(COMMAND \"${CMAKE_STRIP}\" \"\$ENV{DESTDIR}${_arg_DESTINATION}/${_arg_OUTPUT_NAME}\" COMMAND_ERROR_IS_FATAL ANY)\nendif()"
		COMPONENT "${_arg_COMPONENT}"
	)

	# FILES, not PROGRAMS: these are read, not executed.
	set(_expected_data)
	foreach(_data IN LISTS _arg_DATA)
		if(NOT EXISTS "${_data}")
			message(FATAL_ERROR "add_cargo_cdylib(${_lib_name}): DATA file '${_data}' does not exist")
		endif()
		install(FILES "${_data}"
			DESTINATION "${_arg_DESTINATION}"
			COMPONENT "${_arg_COMPONENT}"
		)
		get_filename_component(_data_name "${_data}" NAME)
		list(APPEND _expected_data "${_arg_DESTINATION}/${_data_name}")
	endforeach()

	# The test gets the directory from pkg-config again, to check DESTINATION
	# against its source. Not with FORCE_INSTALL_PREFIX, which intentionally
	# moves the destination.
	set(_pkg_args)
	if(_arg_VERIFY_DESTINATION_FROM AND NOT FORCE_INSTALL_PREFIX)
		list(LENGTH _arg_VERIFY_DESTINATION_FROM _count)
		if(NOT _count EQUAL 2)
			message(FATAL_ERROR "add_cargo_cdylib(${_lib_name}): VERIFY_DESTINATION_FROM takes a pkg-config module and a variable name")
		endif()
		list(GET _arg_VERIFY_DESTINATION_FROM 0 _pkg_module)
		list(GET _arg_VERIFY_DESTINATION_FROM 1 _pkg_variable)
		list(APPEND _pkg_args "-DPKG_MODULE=${_pkg_module}" "-DPKG_VARIABLE=${_pkg_variable}")
	endif()

	set(_data_args)
	if(_expected_data)
		string(REPLACE ";" "|" _expected_data "${_expected_data}")
		list(APPEND _data_args "-DEXPECTED_DATA=${_expected_data}")
	endif()

	string(REPLACE ";" "|" _symbols "${_arg_SYMBOLS}")
	add_test(
		NAME install-${_arg_COMPONENT}
		COMMAND ${CMAKE_COMMAND}
			${_pkg_args}
			${_data_args}
			"-DBUILD_DIR=${CMAKE_BINARY_DIR}"
			"-DSTAGE_DIR=${CMAKE_BINARY_DIR}/install-test/${_arg_COMPONENT}"
			"-DCOMPONENT=${_arg_COMPONENT}"
			"-DEXPECTED=${_arg_DESTINATION}/${_arg_OUTPUT_NAME}"
			"-DSYMBOLS=${_symbols}"
			"-DSOURCE_DIR=${CMAKE_SOURCE_DIR}"
			"-DPACKAGE_VERSION=${PACKAGE_DEB_VERSION}"
			-P "${CMAKE_SOURCE_DIR}/cmake/tests/check-installed-module.cmake"
	)

	# Checks the cargo build output itself, before the install(CODE) step
	# above strips it for the package.
	add_test(
		NAME release-debug-info-${_arg_COMPONENT}
		COMMAND ${CMAKE_COMMAND}
			"-DMODULE=${CARGO_OUTPUT_DIR}/lib${_lib_name}.so"
			-P "${CMAKE_SOURCE_DIR}/cmake/tests/check-release-debug-info.cmake"
	)

	if(EVOLUTION_JMAP_SANITIZER)
		add_test(
			NAME sanitizer-${_arg_COMPONENT}
			COMMAND ${CMAKE_COMMAND}
				"-DMODULE=${CARGO_OUTPUT_DIR}/lib${_lib_name}.so"
				-P "${CMAKE_SOURCE_DIR}/cmake/tests/check-sanitized-module.cmake"
		)
	endif()
endfunction()
