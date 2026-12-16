#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Pull a prebuilt CI image and give it the local name that the CI scripts use.
# The exit status is not zero when the pull fails, and the caller then builds
# the image. The pull needs no login on a public registry. CI logs in first.
#
# Usage: ci/pull-image.sh gui-scenario|dovecot-oracle|tsan LOCAL_IMAGE
# CI_IMAGE_REGISTRY changes the registry path.

set -uo pipefail
cd "$(dirname "$0")/.."

[ "$#" -eq 2 ] || { echo "usage: ci/pull-image.sh NAME LOCAL_IMAGE" >&2; exit 2; }
name=$1
local_image=$2
tag=$(ci/image-tag.sh "$name") || exit 2
remote="${CI_IMAGE_REGISTRY:-ghcr.io/muelli/evolution-jmap}/${name}:${tag}"

for attempt in 1 2 3; do
	if out=$(podman pull --quiet "$remote" 2>&1); then
		podman tag "$remote" "$local_image" || exit 1
		echo "pull-image: using ${remote}" >&2
		exit 0
	fi
	# A missing or private image does not appear on a retry.
	if grep -qiE 'unauthorized|denied|manifest unknown|not found|name unknown' <<<"$out"; then
		break
	fi
	[ "$attempt" -lt 3 ] && sleep $((attempt * 5))
done
echo "pull-image: cannot pull ${remote}" >&2
exit 1
