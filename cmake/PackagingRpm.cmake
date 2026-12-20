# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later

include_guard(GLOBAL)

# Add RPM to the default CPack generators only when `rpmbuild` exists.
# Release jobs run `cmake --build <dir> --target package`.
# Some release images do not ship `rpmbuild`.
# If CPack adds RPM anyway, `cpack` fails with
# "RPM package requires rpmbuild executable".
# This failure also blocks `.deb` output.
# Run `ci/rpm.sh` to build RPM packages in a Fedora container.
find_program(RPMBUILD_EXECUTABLE rpmbuild)
if(RPMBUILD_EXECUTABLE AND NOT "RPM" IN_LIST CPACK_GENERATOR)
	list(APPEND CPACK_GENERATOR RPM)
endif()

set(CPACK_RPM_COMPONENT_INSTALL ON)
set(CPACK_RPM_MAIN_COMPONENT "collection-backend")

set(CPACK_RPM_FILE_NAME "RPM-DEFAULT")
set(CPACK_RPM_PACKAGE_RELOCATABLE OFF)
set(CPACK_RPM_PACKAGE_DESCRIPTION
	"Backends that let Evolution and evolution-data-server speak JMAP."
)

pkg_check_variable(EVOLUTION_PRIVATE_LIB_DIR evolution-shell-3.0 privlibdir)
if(NOT EVOLUTION_PRIVATE_LIB_DIR)
	message(FATAL_ERROR
		"evolution-shell-3.0 reports no privlibdir; RPM dependency scanning "
		"cannot validate private Evolution library linkage")
endif()

set(CPACK_RPM_EXCLUDE_FROM_AUTO_FILELIST_ADDITION
	"${EVOLUTION_PRIVATE_LIB_DIR}"
)

set(CPACK_RPM_PACKAGE_LICENSE "AGPL-3.0-or-later")
set(CPACK_RESOURCE_FILE_LICENSE "${CMAKE_SOURCE_DIR}/LICENSES/AGPL-3.0-or-later.txt")

set(CPACK_RPM_PACKAGE_GROUP "Applications/Productivity")

# The debuginfo RPM: rpmbuild's own %debug_package moves the debug info of the
# modules into ${PACKAGE_NAME}-debuginfo, named by GNU build ID, and strips
# the main RPM. CPACK_RPM_DEBUGINFO_PACKAGE does not work here: CPack looks
# for debug info only in files with a relative install path and no
# CPACK_RPM_USER_FILELIST entry, and the modules have both.
# The binaries name /build as the source tree (cmake/Rust.cmake), so the
# package has no source files and no debugsource RPM.
set(CPACK_RPM_SPEC_MORE_DEFINE "%undefine _debugsource_packages\n%debug_package")

# This RPM payload ships no helper scripts or service files.
# Keep explicit Requires unset.
# Let automatic ELF dependency generation provide runtime Requires.

set(CPACK_RPM_USER_FILELIST
	"%attr(-,root,root) ${EDS_BOOK_BACKEND_DIR}/libebookbackendjmap.so"
	"%attr(-,root,root) ${EDS_CAL_BACKEND_DIR}/libecalbackendjmap.so"
	"%attr(-,root,root) ${CAMEL_PROVIDER_DIR}/libcameljmap.so"
	"%attr(-,root,root) ${CAMEL_PROVIDER_DIR}/libcameljmap.urls"
	"%attr(-,root,root) ${EDS_REGISTRY_MODULE_DIR}/module-jmap-backend.so"
	"%attr(-,root,root) ${EVOLUTION_MODULE_DIR}/module-jmap-configuration.so"
	"%attr(-,root,root) ${CMAKE_INSTALL_PREFIX}/share/gtksourceview-4/language-specs/sieve.lang"
	"%attr(-,root,root) ${CMAKE_INSTALL_PREFIX}/share/metainfo/org.gnome.Evolution.Extension.evolution-jmap.metainfo.xml"
	"%exclude /usr/share/doc/${PACKAGE_NAME}/changelog.gz"
	"%license /usr/share/doc/${PACKAGE_NAME}/copyright"
	"%doc /usr/share/doc/${PACKAGE_NAME}/third-party-notices"
	"%exclude /usr/share/lintian/overrides/${PACKAGE_NAME}"
)

if(INSTALLED_CATALOGUES)
	foreach(_catalogue IN LISTS INSTALLED_CATALOGUES)
		if(_catalogue MATCHES "^/usr/share/locale/([^/]+)/")
			set(_catalogue_lang "${CMAKE_MATCH_1}")
			list(APPEND CPACK_RPM_USER_FILELIST "%lang(${_catalogue_lang}) %attr(-,root,root) ${_catalogue}")
		else()
			list(APPEND CPACK_RPM_USER_FILELIST "%attr(-,root,root) ${_catalogue}")
		endif()
	endforeach()
endif()

find_program(RPMBUILD_EXECUTABLE rpmbuild)
find_program(RPMLINT_EXECUTABLE rpmlint)
if(RPMBUILD_EXECUTABLE AND RPMLINT_EXECUTABLE)
	add_test(
		NAME package-rpm
		COMMAND ${CMAKE_COMMAND} -E env
			"BUILD_DIR=${CMAKE_BINARY_DIR}"
			bash -lc
			"set -euo pipefail; cmake --build \"$BUILD_DIR\"; rm -f \"$BUILD_DIR\"/*.rpm; cpack --config \"$BUILD_DIR/CPackConfig.cmake\" -G RPM --verbose -B \"$BUILD_DIR\""
	)

	# `--strict` treats warnings as failures. This matches the lintian gate.
	add_test(
		NAME package-rpm-lint
		COMMAND ${CMAKE_COMMAND} -E env
			"BUILD_DIR=${CMAKE_BINARY_DIR}"
			"RPMLINT_EXECUTABLE=${RPMLINT_EXECUTABLE}"
			bash -lc
			"set -euo pipefail; shopt -s nullglob; set -- \"$BUILD_DIR\"/*.rpm; if [ \"$#\" -eq 0 ]; then echo 'package-rpm-lint: no RPM packages produced' >&2; exit 1; fi; \"$RPMLINT_EXECUTABLE\" --strict \"$@\""
	)

	set_tests_properties(package-rpm-lint PROPERTIES DEPENDS package-rpm)
endif()
