#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script makes the screenshots and videos for the project website. It
# runs the showcase scenarios in ci/showcase/scenarios/ in the container of
# ci/gui-scenario/run.sh (the real Evolution under Xvfb against jmap-mockd),
# then converts the raw output into website/media/. See docs/showcase.md.
#
# Usage: ci/showcase/run.sh [--build] [--no-finish] [SCENARIO...]
# Without SCENARIO, it runs all showcase scenarios.
#
# --build builds the tree into build/ first, inside a container with the
# development packages (the image of Containerfile.ci). Use it on a host
# that has no Evolution development packages. Without --build, the script
# uses the existing build/ tree.
# --no-finish stops after the scenarios and leaves the raw files in
# build/showcase/raw/.
#
# Variables: SHOWCASE_BUILD (build tree, default build), SHOWCASE_IMAGE (image
# that runs the scenarios, default of ci/gui-scenario/run.sh).

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD="${SHOWCASE_BUILD:-$ROOT/build}"
IMAGE="${SHOWCASE_IMAGE:-localhost/evolution-jmap-gui-scenario}"
BUILD_IMAGE="${SHOWCASE_BUILD_IMAGE:-localhost/evolution-jmap-ci}"
OUT="$ROOT/build/showcase"
COMPONENTS=(book-backend cal-backend camel-provider collection-backend config-module translations)

build=0
finish=1
while :; do
	case "${1-}" in
	--build) build=1 ;;
	--no-finish) finish=0 ;;
	*) break ;;
	esac
	shift
done

scenarios=("$@")
if [ "${#scenarios[@]}" -eq 0 ]; then
	mapfile -t scenarios < <(cd "$ROOT/ci/showcase/scenarios" && find . -name '*.py' -printf '%f\n' | sed 's/\.py$//' | sort)
fi
for scenario in "${scenarios[@]}"; do
	[ -f "$ROOT/ci/showcase/scenarios/$scenario.py" ] || {
		echo "showcase: no scenario $scenario" >&2
		exit 2
	}
done

if [ "$build" -eq 1 ]; then
	if ! podman image exists "$BUILD_IMAGE"; then
		podman build -f "$ROOT/Containerfile.ci" -t "$BUILD_IMAGE" "$ROOT" || exit 2
	fi
	mkdir -p "$BUILD"
	podman run --rm --userns=keep-id -e HOME=/tmp/home -e CARGO_HOME="$BUILD/cargo-home" \
		-v "$ROOT:$ROOT:Z" -w "$ROOT" "$BUILD_IMAGE" \
		bash -c 'mkdir -p /tmp/home && cmake -S . -B "$0" -G Ninja && cmake --build "$0"' "$BUILD" || exit 2
fi

mock="$BUILD/cargo-target/release/jmap-mockd"
[ -x "$mock" ] || {
	echo "showcase: no jmap-mockd at $mock. Build the tree first, or use --build." >&2
	exit 2
}

if ! podman image exists "$IMAGE"; then
	podman build -f "$ROOT/ci/gui-scenario/Containerfile" -t "$IMAGE" "$ROOT/ci" || exit 2
fi

rm -rf "$OUT/stage" "$OUT/overlay"
mkdir -p "$OUT/raw" "$OUT/stage"

# The installed components. cmake is in the build image, not always on the host.
if command -v cmake >/dev/null 2>&1; then
	for component in "${COMPONENTS[@]}"; do
		DESTDIR="$OUT/stage" cmake --install "$BUILD" --component "$component" >/dev/null || exit 2
	done
else
	podman image exists "$BUILD_IMAGE" || podman build -f "$ROOT/Containerfile.ci" -t "$BUILD_IMAGE" "$ROOT" || exit 2
	podman run --rm --userns=keep-id -v "$ROOT:$ROOT:Z" -w "$ROOT" "$BUILD_IMAGE" bash -c '
		for component in "${@:2}"; do
			DESTDIR="$1" cmake --install "$0" --component "$component" >/dev/null || exit 1
		done' "$BUILD" "$OUT/stage" "${COMPONENTS[@]}" || exit 2
fi

# ci/gui-scenario/run.sh looks for its scenarios next to itself, so build a copy
# of that directory that also holds the showcase scenarios and their helpers.
overlay="$OUT/overlay"
mkdir -p "$overlay/ci"
cp -r "$ROOT/ci/gui-scenario" "$overlay/ci/gui-scenario"
cp "$ROOT/ci/showcase/showcase.py" "$overlay/ci/gui-scenario/"
cp "$ROOT/ci/showcase/scenarios/"*.py "$overlay/ci/gui-scenario/scenarios/"

# Evolution crashes now and then at startup. A scenario that fails gets two more tries.
run_one() {
	podman run --rm --userns=keep-id -u 0 \
		-v "$overlay:$overlay:Z" \
		-v "$OUT/stage:/stage:Z" \
		-v "$mock:/usr/local/bin/jmap-mockd:ro" \
		-v "$OUT/raw:$OUT/raw:Z" \
		-w "$overlay" \
		-e HOST_UID="$(id -u)" \
		-e HOST_GID="$(id -g)" \
		-e GUI_SCENARIO_ARTIFACTS="$OUT/raw" \
		-e JMAP_MOCKD=/usr/local/bin/jmap-mockd \
		-e GUI_SCENARIO_BUILD="$BUILD" \
		"$IMAGE" \
		bash -c '
			trap '\''chown -R "$HOST_UID:$HOST_GID" "$GUI_SCENARIO_ARTIFACTS"'\'' EXIT
			cp -a --no-preserve=ownership,mode /stage/. /
			ci/gui-scenario/run.sh --host --geometry 1280x800 "$@"
		' run.sh "$1"
}

status=0
for scenario in "${scenarios[@]}"; do
	for attempt in 1 2 3; do
		run_one "$scenario" && break
		echo "showcase: $scenario failed (try $attempt of 3)" >&2
		[ "$attempt" -lt 3 ] || status=1
	done
done
rm -rf "$OUT/overlay" "$OUT/stage"
[ "$status" -eq 0 ] || exit "$status"

[ "$finish" -eq 1 ] || exit 0
exec python3 "$ROOT/ci/showcase/finish.py" "$OUT/raw" "$ROOT/website/media"
