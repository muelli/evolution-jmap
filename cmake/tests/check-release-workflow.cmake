# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Reads the release workflow as a document, without running it. Run with
# `cmake -P`; the caller sets:
#
#   SOURCE_DIR    the checkout root, which is where the CI configs live
#
# Only a pushed tag runs a release workflow. Thus an error shows only when a
# release is already half-published. The properties below do not need a
# run, and an ordinary edit can silently break each one:
#
# 1. The release attests all that it publishes, and publishes all that it
#    attests. A missing Sigstore provenance is invisible. An artifact that is
#    in the release but not in the attestation step downloads like the signed
#    artifacts. `gh attestation verify` on it fails with "no attestation
#    found", which looks like a tool problem, not a gap. The same glob on
#    both sides makes the two sets equal by construction.
# 2. The workflow builds the package and releases it. The purpose of the
#    release workflow is `apt install ./evolution-jmap.deb` from a nightly.
#    If a release silently stops carrying the package, no other check finds
#    the regression.
# 3. Each CI config that pins the shared image pins the *same* image.
#    dpkg-shlibdeps derives the .deb dependencies from the EDS in that image.
#    A release built in an old image declares dependencies on a distribution
#    that no test uses.
# 4. The package SBOM is attested against the package. The SBOM file is a
#    release artifact, so (1) gives it provenance. But (1) cannot show which
#    package the SBOM describes. An `actions/attest-sbom` step with the .deb
#    as subject and the SBOM from dist/ lets `gh attestation verify
#    --predicate-type https://cyclonedx.org/bom` show that.
# 5. The release feeds the APT repository. The release creates `-rc` tags as
#    pre-releases, because the stable suite is every release that is not a
#    pre-release. A job starts apt-repo.yml on master after the release job,
#    because a release made with GITHUB_TOKEN starts no other workflow, and a
#    Pages deploy from a tag run does not go live. The job then waits until
#    the suite lists the version. apt-repo.yml takes the signing key as a
#    secret and deploys to Pages. If one link breaks, no error shows until a
#    user runs `apt update`.
#    The nightly workflow feeds the nightly suite the same way. It builds in
#    the pinned image (3 covers the digest) and passes the version override.
#    apt-repo.yml must keep the `nightly` release out of the other suites.

cmake_minimum_required(VERSION 3.14)

if(NOT DEFINED SOURCE_DIR)
	message(FATAL_ERROR "-DSOURCE_DIR= is required")
endif()

set(RELEASE_WORKFLOW ".github/workflows/release.yml")
set(CI_IMAGE_REPO "ghcr.io/muelli/evolution-jmap/ci-image")

if(NOT EXISTS "${SOURCE_DIR}/${RELEASE_WORKFLOW}")
	message(FATAL_ERROR "${RELEASE_WORKFLOW} does not exist; nothing publishes a release")
endif()
file(READ "${SOURCE_DIR}/${RELEASE_WORKFLOW}" _release_text)

# From here, read line by line. Semicolons are list separators, but a
# workflow has none. Brackets also change list splitting, and a workflow has
# many, so escape them.
string(REPLACE "[" "\\[" _release_text_escaped "${_release_text}")
string(REPLACE "\n" ";" _lines "${_release_text_escaped}")

#
# 1. Attested set == published set.
#

# `subject-path:` takes one value on the same line as the key, or a block
# scalar with more-indented lines below it. Workflows use both forms, so read
# both. Compare the entries as written: two different globs that match the
# same files today are the drift that this check must find.
#
# Only the subjects of the build provenance step count here. Other attest
# actions also take `subject-path:`, and the SBOM step (4) names only the
# package. That subset must not enter the set that must equal the published
# set. A step starts at a list entry whose first key can open a step. Its
# `uses:` gives its action.
set(_attested)
set(_in_subject_block FALSE)
set(_subject_indent "")
set(_found_subject_path FALSE)
set(_step_action "")
foreach(_line IN LISTS _lines)
	if(_line MATCHES "^[ \t]*-[ \t]+(name|uses|run|id|if|with|env):")
		set(_step_action "")
	endif()
	if(_line MATCHES "^[ \t]*-?[ \t]*uses:[ \t]*([^ \t#]+)")
		set(_step_action "${CMAKE_MATCH_1}")
	endif()
	# Test the step first: a second MATCHES in the same condition overwrites
	# the CMAKE_MATCH_<n> of the key match.
	if(_step_action MATCHES "^actions/attest-build-provenance@"
			AND _line MATCHES "^([ \t]*)subject-path:[ \t]*(.*)$")
		set(_found_subject_path TRUE)
		set(_subject_indent "${CMAKE_MATCH_1}")
		set(_value "${CMAKE_MATCH_2}")
		string(STRIP "${_value}" _value)
		if(_value STREQUAL "|" OR _value STREQUAL ">" OR _value STREQUAL "")
			set(_in_subject_block TRUE)
		elseif(_value MATCHES "dist/")
			list(APPEND _attested "${_value}")
		endif()
	elseif(_in_subject_block)
		if(_line MATCHES "^[ \t]*$")
			# A blank line in a block scalar is content, not its end.
		elseif(_line MATCHES "^${_subject_indent}[ \t]+(.*)$")
			set(_entry "${CMAKE_MATCH_1}")
			string(REGEX REPLACE "^-[ \t]+" "" _entry "${_entry}")
			string(STRIP "${_entry}" _entry)
			list(APPEND _attested "${_entry}")
		else()
			set(_in_subject_block FALSE)
		endif()
	endif()
endforeach()

if(NOT _found_subject_path)
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} has no actions/attest-build-provenance step with a "
		"subject-path:, so it attests nothing; every published artifact is meant "
		"to carry Sigstore provenance (see docs/verifying-artifacts.md)")
endif()

# What `gh release create` uploads: the tokens with dist/ on the logical line
# of that command. The tag and `--generate-notes` are not files, and each
# artifact goes through the release directory.
string(REGEX REPLACE "\\\\\n[ \t]*" " " _joined "${_release_text}")
string(REPLACE "[" "\\[" _joined "${_joined}")
string(REPLACE "\n" ";" _joined_lines "${_joined}")
set(_published)
set(_found_create FALSE)
foreach(_line IN LISTS _joined_lines)
	if(_line MATCHES "gh release create")
		set(_found_create TRUE)
		string(REPLACE "\t" " " _line "${_line}")
		string(REPLACE " " ";" _tokens "${_line}")
		foreach(_token IN LISTS _tokens)
			if(_token MATCHES "dist/")
				list(APPEND _published "${_token}")
			endif()
		endforeach()
	endif()
endforeach()

if(NOT _found_create)
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} never runs `gh release create`, so no artifact "
		"reaches anyone")
endif()
if(NOT _published)
	message(FATAL_ERROR
		"`gh release create` in ${RELEASE_WORKFLOW} uploads nothing from dist/, "
		"which is where every artifact is collected and checksummed")
endif()

list(REMOVE_DUPLICATES _attested)
list(REMOVE_DUPLICATES _published)
list(SORT _attested)
list(SORT _published)

if(NOT _attested STREQUAL _published)
	string(REPLACE ";" "\n  " _attested_text "${_attested}")
	string(REPLACE ";" "\n  " _published_text "${_published}")
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} attests one set of paths and publishes another:\n"
		"  attested:\n  ${_attested_text}\n"
		"  published:\n  ${_published_text}\n"
		"An artifact in the second list and not the first ships without "
		"provenance; one in the first and not the second is attested and then "
		"never released. Write the same glob on both sides — `dist/*` for both "
		"— so adding an artifact cannot separate them.")
endif()

#
# 2. The package is built, and it is released.
#
set(_builds_package FALSE)
set(_publishes_package FALSE)
foreach(_line IN LISTS _lines)
	if(_line MATCHES "--target[ \t]+package" OR _line MATCHES "(^|[ \t])cpack([ \t]|$)")
		set(_builds_package TRUE)
	endif()
	if(_line MATCHES "\\.deb" AND _line MATCHES "dist")
		set(_publishes_package TRUE)
	endif()
endforeach()

if(NOT _builds_package)
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} never builds the binary package (no `cpack`, no "
		"`--target package`); a release that carries no .deb is one nobody can "
		"`apt install ./evolution-jmap.deb`")
endif()
if(NOT _publishes_package)
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} builds a package and never copies a .deb into "
		"dist/, so it is built on the runner and thrown away with it")
endif()

#
# 3. One pinned image, everywhere.
#
file(GLOB _ci_configs
	"${SOURCE_DIR}/.github/workflows/*.yml"
	"${SOURCE_DIR}/.gitlab-ci.yml"
)
set(_digests)
set(_referring_files)
foreach(_config IN LISTS _ci_configs)
	file(READ "${_config}" _text)
	file(RELATIVE_PATH _relative "${SOURCE_DIR}" "${_config}")
	# ci-image.yml *builds* the image, so a digest in it is an output, not a
	# pin.
	if(_relative MATCHES "ci-image\\.yml$")
		continue()
	endif()
	string(REGEX MATCHALL "${CI_IMAGE_REPO}@sha256:[0-9a-f]+" _matches "${_text}")
	foreach(_match IN LISTS _matches)
		string(REGEX REPLACE "^.*@" "" _digest "${_match}")
		list(APPEND _digests "${_digest}")
		list(APPEND _referring_files "${_relative}:${_digest}")
	endforeach()
endforeach()

if(NOT _digests)
	message(FATAL_ERROR
		"no CI config pins ${CI_IMAGE_REPO} by digest, so the build environment "
		"is whatever the tag pointed at that day")
endif()

list(REMOVE_DUPLICATES _digests)
list(LENGTH _digests _digest_count)
if(NOT _digest_count EQUAL 1)
	string(REPLACE ";" "\n  " _referring_text "${_referring_files}")
	message(FATAL_ERROR
		"the shared CI image is pinned to ${_digest_count} different digests:\n"
		"  ${_referring_text}\n"
		"Every config must pin the same one, or the .deb a release publishes is "
		"linked against, and declares dependencies from, a different "
		"distribution than CI tests.")
endif()

# The release workflow must pin the image too: dpkg-shlibdeps makes the
# package Depends from the modules and the libraries in that image.
set(_release_pins FALSE)
foreach(_entry IN LISTS _referring_files)
	if(_entry MATCHES "^${RELEASE_WORKFLOW}:")
		set(_release_pins TRUE)
	endif()
endforeach()
if(NOT _release_pins)
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} does not pin ${CI_IMAGE_REPO} by digest, so the "
		"package it publishes is not built in the environment CI tests in")
endif()

#
# 4. The SBOM is attested against the package.
#
# Single-line values only: the SBOM step names one package glob and one file.
# A block scalar here is a change that a reviewer must examine.
set(_step_action "")
set(_sbom_subjects)
set(_sbom_paths)
foreach(_line IN LISTS _lines)
	if(_line MATCHES "^[ \t]*-[ \t]+(name|uses|run|id|if|with|env):")
		set(_step_action "")
	endif()
	if(_line MATCHES "^[ \t]*-?[ \t]*uses:[ \t]*([^ \t#]+)")
		set(_step_action "${CMAKE_MATCH_1}")
	endif()
	if(NOT _step_action MATCHES "^actions/attest-sbom@")
		continue()
	endif()
	# Read the full value: the SBOM name contains `${{ github.ref_name }}`,
	# with its spaces.
	if(_line MATCHES "^[ \t]*(subject-path|sbom-path):[ \t]*(.*)$")
		set(_key "${CMAKE_MATCH_1}")
		string(STRIP "${CMAKE_MATCH_2}" _value)
		if(_key STREQUAL "subject-path")
			list(APPEND _sbom_subjects "${_value}")
		else()
			list(APPEND _sbom_paths "${_value}")
		endif()
	endif()
endforeach()

set(_sbom_covers_package FALSE)
foreach(_subject IN LISTS _sbom_subjects)
	if(_subject MATCHES "^dist/.*\\.deb$")
		set(_sbom_covers_package TRUE)
	endif()
endforeach()
set(_sbom_is_released FALSE)
foreach(_path IN LISTS _sbom_paths)
	if(_path MATCHES "^dist/.*\\.cdx\\.json$")
		set(_sbom_is_released TRUE)
	endif()
endforeach()

if(NOT _sbom_covers_package)
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} has no actions/attest-sbom step whose subject-path: "
		"is the .deb in dist/, so nothing ties the published SBOM to the package "
		"it describes")
endif()
if(NOT _sbom_is_released)
	message(FATAL_ERROR
		"the actions/attest-sbom step in ${RELEASE_WORKFLOW} does not attest a "
		"CycloneDX SBOM from dist/ (sbom-path: dist/....cdx.json), so the SBOM it "
		"signs is not the one the release publishes")
endif()

#
# 5. The release feeds the APT repository.
#
set(APT_WORKFLOW ".github/workflows/apt-repo.yml")
if(NOT EXISTS "${SOURCE_DIR}/${APT_WORKFLOW}")
	message(FATAL_ERROR "${APT_WORKFLOW} does not exist; nothing publishes the APT repository")
endif()
file(READ "${SOURCE_DIR}/${APT_WORKFLOW}" _apt_text)

if(NOT _release_text MATCHES "-rc[^\n]*--prerelease")
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} does not mark a tag with -rc as a pre-release "
		"(--prerelease), so a release candidate would enter the stable APT suite")
endif()
string(FIND "${_release_text}" "\n  apt-repo:\n" _job_pos)
if(_job_pos EQUAL -1)
	message(FATAL_ERROR "${RELEASE_WORKFLOW} has no apt-repo job, so a release does not update the APT repository")
endif()
string(SUBSTRING "${_release_text}" ${_job_pos} -1 _apt_job)
# A Pages deploy from a tag run logs success, but the site keeps the old
# index. The same deploy from master goes live. Thus the release starts
# apt-repo.yml on master (workflow_dispatch, the one event that the job
# token may start) and waits until the suite lists the version.
if(NOT _apt_job MATCHES "needs:[ \t]*\\[release\\]")
	message(FATAL_ERROR "the apt-repo job in ${RELEASE_WORKFLOW} must `needs: [release]`")
endif()
if(_apt_job MATCHES "uses:[ \t]*\\./\\.github/workflows/apt-repo\\.yml")
	message(FATAL_ERROR
		"the apt-repo job in ${RELEASE_WORKFLOW} calls apt-repo.yml in the tag "
		"run, whose Pages deploy does not go live; start it on master instead")
endif()
if(NOT _apt_job MATCHES "gh workflow run apt-repo\\.yml[^\n]*--ref master")
	message(FATAL_ERROR
		"the apt-repo job in ${RELEASE_WORKFLOW} does not run "
		"`gh workflow run apt-repo.yml ... --ref master`")
endif()
if(NOT _apt_job MATCHES "permissions:[ \t]*\n[ \t]+actions:[ \t]*write")
	message(FATAL_ERROR
		"the apt-repo job in ${RELEASE_WORKFLOW} needs `actions: write` to "
		"start apt-repo.yml")
endif()
if(_release_text MATCHES "\npermissions:[^\n]*\n([ \t]+[^\n]*\n)*[ \t]+actions:")
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} gives `actions:` to every job; give it to the "
		"apt-repo job only")
endif()
if(NOT _apt_job MATCHES "ci/apt-wait-version\\.sh \"\\$\\{GITHUB_REF_NAME\\}\"")
	message(FATAL_ERROR
		"the apt-repo job in ${RELEASE_WORKFLOW} does not wait with "
		"`ci/apt-wait-version.sh \"${GITHUB_REF_NAME}\"`, so a deploy that "
		"does not go live passes")
endif()
foreach(_needle "workflow_call:" "workflow_dispatch:" "APT_SIGNING_KEY:"
		"actions/deploy-pages@" "name: github-pages" "ci/apt-repo.sh"
		"cmake/tests/check-apt-repo.sh")
	string(FIND "${_apt_text}" "${_needle}" _pos)
	if(_pos EQUAL -1)
		message(FATAL_ERROR "${APT_WORKFLOW} lacks `${_needle}`")
	endif()
endforeach()

set(NIGHTLY_WORKFLOW ".github/workflows/nightly-deb.yml")
if(NOT EXISTS "${SOURCE_DIR}/${NIGHTLY_WORKFLOW}")
	message(FATAL_ERROR "${NIGHTLY_WORKFLOW} does not exist; nothing builds nightly packages")
endif()
file(READ "${SOURCE_DIR}/${NIGHTLY_WORKFLOW}" _nightly_text)
if(NOT _nightly_text MATCHES "${CI_IMAGE_REPO}@sha256:")
	message(FATAL_ERROR "${NIGHTLY_WORKFLOW} does not build in the pinned ${CI_IMAGE_REPO} image")
endif()
foreach(_needle "branches: [master]" "DEB_VERSION_OVERRIDE" "ci/nightly-version.sh"
		"gh release upload nightly" "uses: ./.github/workflows/apt-repo.yml"
		"attest-build-provenance@" "dbgsym/*.ddeb")
	string(FIND "${_nightly_text}" "${_needle}" _pos)
	if(_pos EQUAL -1)
		message(FATAL_ERROR "${NIGHTLY_WORKFLOW} lacks `${_needle}`")
	endif()
endforeach()
if(NOT _nightly_text MATCHES "APT_SIGNING_KEY:[ \t]*\\$\\{\\{[ \t]*secrets\\.APT_SIGNING_KEY[ \t]*\\}\\}")
	message(FATAL_ERROR "${NIGHTLY_WORKFLOW} does not pass secrets.APT_SIGNING_KEY to apt-repo.yml")
endif()
# The nightly release goes to the nightly suite only, never to testing.
if(NOT _apt_text MATCHES "\"\\$tag\" = nightly[^\n]*\n[^\n]*debs/nightly/[^\n]*\n[ \t]*continue")
	message(FATAL_ERROR "${APT_WORKFLOW} must send the nightly release to debs/nightly and skip testing")
endif()

#
# 6. The dbgsym debug package reaches the release and the APT repository.
#
# cpack writes it as `*.ddeb`, next to the main `*.deb` (see
# cmake/tests/check-deb-debuginfo.cmake). Property 1 above already requires
# the release to attest and publish the same `dist/*` glob, so once the
# `.ddeb` lands in `dist/`, it is attested and released like any other
# artifact. This property only has to show that it lands there, that the
# APT workflow downloads it from the release, and that the repository
# script indexes it.
if(NOT _release_text MATCHES "build/\\*\\.ddeb")
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} never uploads build/*.ddeb from the package job, "
		"so the dbgsym debug package it builds never reaches the release job")
endif()
if(NOT _release_text MATCHES "deb/\\*\\.ddeb")
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} never copies deb/*.ddeb into dist/, so a release "
		"carries no debug package for a user's crash backtrace")
endif()
if(NOT _apt_text MATCHES "\\*\\.ddeb")
	message(FATAL_ERROR
		"${APT_WORKFLOW} never downloads a release's *.ddeb assets, so the "
		"APT repository never carries the dbgsym package")
endif()
set(APT_REPO_SCRIPT "ci/apt-repo.sh")
file(READ "${SOURCE_DIR}/${APT_REPO_SCRIPT}" _apt_repo_sh_text)
if(NOT _apt_repo_sh_text MATCHES "\\*\\.ddeb")
	message(FATAL_ERROR
		"${APT_REPO_SCRIPT} never looks for a *.ddeb, so it would not index a "
		"dbgsym package into the pool")
endif()

#
# 7. SHA256SUMS names each file by its asset name.
#
# GitHub changes "~" to "." in an asset name, so the package of a release
# candidate downloads under another name. ci/release-checksums.sh renames the
# files and writes SHA256SUMS (cmake/tests/check-release-checksums.sh). It
# must run after the last file lands in dist/, and nothing else may write
# SHA256SUMS.
string(FIND "${_release_text}" "ci/release-checksums.sh dist" _checksums_pos)
if(_checksums_pos EQUAL -1)
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} does not run `ci/release-checksums.sh dist`, so "
		"SHA256SUMS can name a package with a \"~\" that no download has")
endif()
if(_release_text MATCHES "sha256sum[^\n]*>[ \t]*[^\n]*SHA256SUMS")
	message(FATAL_ERROR
		"${RELEASE_WORKFLOW} writes SHA256SUMS itself; leave that to "
		"ci/release-checksums.sh")
endif()
foreach(_needle "cp deb/*.deb dist/" "cp deb/*.ddeb dist/" "ci/sbom.sh")
	string(FIND "${_release_text}" "${_needle}" _needle_pos)
	if(_needle_pos EQUAL -1 OR _needle_pos GREATER _checksums_pos)
		message(FATAL_ERROR
			"${RELEASE_WORKFLOW} must run `${_needle}` before "
			"ci/release-checksums.sh, or SHA256SUMS misses that file")
	endif()
endforeach()

#
# 8. The release ships jmap-mockd without its debug info.
#
# The `dist` profile of rust/Cargo.toml strips it (50 MB to about 9 MB). The
# reproducibility check and the steps in docs/verifying-artifacts.md must
# build the same profile, or a user who rebuilds the tag gets other bytes.
set(_dist_users
	"${RELEASE_WORKFLOW}" "ci/reproducible.sh" "docs/verifying-artifacts.md")
foreach(_file IN LISTS _dist_users)
	file(READ "${SOURCE_DIR}/${_file}" _text)
	if(NOT _text MATCHES "cargo build --profile dist --locked -p jmap-mock"
			OR NOT _text MATCHES "target/dist/jmap-mockd")
		message(FATAL_ERROR
			"${_file} does not build and use target/dist/jmap-mockd "
			"(`cargo build --profile dist --locked -p jmap-mock`), so it is not "
			"the binary that a release ships")
	endif()
	if(_text MATCHES "target/release/jmap-mockd")
		message(FATAL_ERROR
			"${_file} still uses target/release/jmap-mockd, the form with its "
			"debug info, which a release does not ship")
	endif()
endforeach()
file(READ "${SOURCE_DIR}/rust/Cargo.toml" _cargo_text)
if(NOT _cargo_text MATCHES "\\[profile\\.dist\\]\ninherits = \"release\"\nstrip = \"debuginfo\"\n")
	message(FATAL_ERROR
		"rust/Cargo.toml has no `[profile.dist]` that inherits `release` and "
		"strips the debug info")
endif()

list(GET _digests 0 _digest)
list(LENGTH _attested _attested_count)
message(STATUS "release workflow: attests and publishes ${_attested_count} path pattern(s): ${_attested}")
message(STATUS "  shared CI image pinned at @${_digest} by every config that names it")
message(STATUS "  SBOM ${_sbom_paths} attested against ${_sbom_subjects}")
message(STATUS "  nightly packages: ${NIGHTLY_WORKFLOW} builds in the pinned image and feeds the nightly suite")
message(STATUS "  APT repository: release starts ${APT_WORKFLOW} on master and waits; -rc tags are pre-releases")
