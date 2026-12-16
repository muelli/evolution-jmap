#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Print the registry tag of a prebuilt CI image: a short SHA-256 over the
# files that the image build reads. The producer (ci-images.yml) and the
# consumers (ci/pull-image.sh) use this script, so they agree on the tag.
#
# Usage: ci/image-tag.sh gui-scenario|dovecot-oracle|tsan

set -euo pipefail
cd "$(dirname "$0")/.."

case "${1-}" in
gui-scenario)
	inputs=(ci/gui-scenario/Containerfile ci/install-deps-functional.sh ci/install-deps-gui-smoke.sh)
	;;
dovecot-oracle)
	inputs=(ci/dovecot-oracle/Containerfile ci/dovecot-oracle/entrypoint.sh)
	;;
tsan)
	inputs=(ci/Containerfile.tsan ci/tsan/smoke.c)
	;;
*)
	echo "usage: ci/image-tag.sh gui-scenario|dovecot-oracle|tsan" >&2
	exit 2
	;;
esac

sha256sum "${inputs[@]}" | sha256sum | cut -c1-16
