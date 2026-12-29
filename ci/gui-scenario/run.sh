#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script runs GUI scenarios: the real Evolution under Xvfb against
# jmap-mockd, driven through AT-SPI. A scenario asserts on the server state
# and on the log, not on pixels. See docs/gui-scenario-tests.md.
#
# Usage: ci/gui-scenario/run.sh [--host | --flatpak] [--live] [--locale LOCALE] [--scale PERCENT]
#   [--geometry WxH] SCENARIO...
# SCENARIO is a file name in ci/gui-scenario/scenarios/, without ".py".
#
# --flatpak is --host with the Evolution of a Flatpak installation. It needs
# org.gnome.Evolution and our extension in $FLATPAK_USER_DIR, a jmap-mockd in
# $JMAP_MOCKD, and a container in which bwrap works. See
# docs/gui-scenario-tests.md. There is no gdb, so a crash has no backtrace.
#
# --locale sets LANG and LC_ALL for the Evolution session (default: C).
# --scale sets org.gnome.desktop.interface text-scaling-factor to PERCENT/100
# (default: the GNOME default, 100). Both reach the scenario script as
# GUI_SCENARIO_LOCALE and GUI_SCENARIO_SCALE.
# --geometry sets the virtual screen size, as WIDTHxHEIGHT (default:
# 1280x1024). The Evolution window stays maximized, so this is also its own
# size. Reaches the scenario script as GUI_SCENARIO_GEOMETRY.
#
# Without --host, the script runs in a rootless podman container with the
# Evolution 3.56 of Ubuntu 26.04 (ci/gui-scenario/Containerfile). It installs
# the components of the host build tree ($GUI_SCENARIO_BUILD, default
# build/) into the container. Build that tree first, on a host whose
# `evolution-shell-3.0` pkg-config version matches the container's.
# $GUI_SCENARIO_MOCKD selects a different jmap-mockd binary.
# With --host, the script runs on this machine. Use --host only in a
# throwaway machine or container: it needs the components installed as root.
#
# With --live, a scenario runs against a real JMAP server instead of
# jmap-mockd: ci/gui-scenario/live_proxy.py relays 127.0.0.1:$GUI_SCENARIO_PORT
# to it, so the account and scenario.Jmap keep using the same loopback
# address either way. Needs three env vars set by the caller, never written
# to this repo and never logged: GUI_SCENARIO_JMAP_URL (the server's own
# reachable address), GUI_SCENARIO_USER and GUI_SCENARIO_PASSWORD (a seeded
# account, e.g. harness/stalwart/seed-manual-test.py's own --state and
# --domain). GUI_SCENARIO_STATE_FILE, if set, names that --state file for a
# scenario to read ids and names from (see scenario.py's live_state()). A
# --live run uses a pasta network, not the dovecot-oracle bridge of the mock
# path: it needs the routes of the host to the server, and that bridge has
# none.
#
# A scenario that names instances in its main() runs one Evolution for each
# at the same time (see docs/gui-scenario-tests.md). In --live mode, the
# second instance reads GUI_SCENARIO_JMAP_URL_2, _USER_2 and _PASSWORD_2.
# GUI_SCENARIO_MAIL_IMAP_URL and _MAIL_SMTP_URL (imap:// and smtp://, _2 for
# the second instance) give that instance stock IMAP and SMTP accounts in
# Evolution instead of JMAP; the checks still read its server over JMAP.
# GUI_SCENARIO_CALDAV_URL (_2 for the second instance) gives that instance a
# stock CalDAV calendar at that collection URL as well.
#
# A scenario that compares against plain IMAP (item 175) needs
# ci/dovecot-oracle.sh running first: `./ci/dovecot-oracle.sh start`. This
# script always joins the same podman network the oracle does
# (DOVECOT_ORACLE_NETWORK, created here if the oracle has not made it yet),
# so such a scenario reaches the oracle by its container name. A scenario
# that does not need IMAP is unaffected: joining the network costs nothing
# and changes no other scenario's behaviour.
#
# GUI_SCENARIO_KILLS, _SEED, _CASES and _BCC_ADDRESS go to the scenario unchanged.
# So do GUI_SCENARIO_IDLE_SECONDS, _DROP_SECONDS, _FREEZE_SECONDS and, with
# --live, GUI_SCENARIO_SMTP_URL, _USER and _PASSWORD (new-mail-no-refresh and
# two-server-shared-mailbox; a loopback SMTP_URL is forwarded as the others), and
# GUI_SCENARIO_COLLEAGUE_USER and _PASSWORD, a second account on the first server.
# scenarios/sigkill-mail-sync.py reads them. The GUI_SCENARIO_SOAK_* settings
# also go to the scenario unchanged; scenarios/soak.py reads them (see
# ci/soak.sh). GUI_SCENARIO_SOAK_LOAD names a file outside this tree, so the
# container mounts it read-only at the same path.
# The GUI_SCENARIO_SCALE_* settings go to scenarios/scale-stalls.py unchanged.
# The upgrade-downgrade scenarios install a released package. The host gets it
# with ci/gui-scenario/fetch-release.sh (GUI_SCENARIO_OLD_VERSION, default
# 0.8.0), and the scenarios read its path in GUI_SCENARIO_OLD_DEB. Before each
# scenario, the container removes that package and installs this build again.
# GUI_SCENARIO_ASAN names an AddressSanitizer runtime, for example the
# libasan.so.8 of GCC. Use it with modules built with
# -DEVOLUTION_JMAP_SANITIZER=address. The container gets the file of the host
# read-only. Evolution and the D-Bus services preload it, and each report goes
# to asan.<pid> in the artifacts of the scenario. A report fails the scenario.
# Leak detection stays off: ci/leak-check.sh covers leaks. A static bwrap
# wrapper, ci/gui-scenario/asan-bwrap.c, keeps the runtime out of the image
# loaders of glycin. Building it needs gcc and a static libc.
# EVOLUTION_JMAP_STALL_MS goes to Evolution and to the D-Bus services. It turns
# on the main-loop stall watchdog. GITHUB_ACTIONS goes to the container: there, a
# failed scenario gets its name in a run annotation. GUI_SCENARIO_LOG_LEVEL sets
# EVOLUTION_JMAP_LOG (default: trace).
#
# Each scenario writes to $GUI_SCENARIO_ARTIFACTS/<scenario>/ (default
# build/gui-scenario/): numbered screenshots of the key steps, the logs of
# Evolution, of the D-Bus services and of the mock, and the scenario
# transcript. A failed scenario also leaves the AT-SPI tree and a recording.

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCENARIOS="$ROOT/ci/gui-scenario/scenarios"
BUILD="${GUI_SCENARIO_BUILD:-$ROOT/build}"
ARTIFACTS="${GUI_SCENARIO_ARTIFACTS:-$ROOT/build/gui-scenario}"
IMAGE="${GUI_SCENARIO_IMAGE:-localhost/evolution-jmap-gui-scenario}"
COMPONENTS=(book-backend cal-backend camel-provider collection-backend config-module translations)
# Must match ci/dovecot-oracle.sh's own default exactly: the whole point is
# for both containers to land on the one network.
DOVECOT_ORACLE_NETWORK="${DOVECOT_ORACLE_NETWORK:-evolution-jmap-gui-scenario}"

usage() {
	echo "usage: ci/gui-scenario/run.sh [--host | --flatpak] [--live] [--locale LOCALE] [--scale PERCENT] [--geometry WxH] SCENARIO..." >&2
	echo "scenarios: $(cd "$SCENARIOS" && find . -name '*.py' -printf '%f ' | sed 's/\.py//g')" >&2
	exit 2
}

# The host build links against the installed Evolution, so the container
# needs the Evolution of the same major.minor. Pick the Ubuntu base by the
# host's version, and rebuild a cached image that has a different one.
evo_major_minor() { cut -d. -f1,2 <<<"$1"; }

ubuntu_for_evolution() {
	case "$1" in
	3.56) echo "docker.io/library/ubuntu:26.04@sha256:0d5255be560e2d2ddcfbfda88549e9e815ef29e7cd7fc62183d5709e6e2963c6" ;;
	*) return 1 ;;
	esac
}

image_evolution() {
	podman run --rm "$1" dpkg-query -W -f='${Version}' evolution-data-server 2>/dev/null
}

prepare_image() {
	local image="$1" host_version wanted base
	host_version="$(pkg-config --modversion evolution-shell-3.0 2>/dev/null)" || {
		echo "gui-scenario: pkg-config has no evolution-shell-3.0 on this host" >&2
		exit 2
	}
	wanted="$(evo_major_minor "$host_version")"
	base="$(ubuntu_for_evolution "$wanted")" || {
		echo "gui-scenario: no Ubuntu base image known for the host's Evolution $host_version; add one to ubuntu_for_evolution()" >&2
		exit 2
	}
	if podman image exists "$image" && [ "$(evo_major_minor "$(image_evolution "$image")")" = "$wanted" ]; then
		return 0
	fi
	if "$ROOT/ci/pull-image.sh" gui-scenario "$image" &&
		[ "$(evo_major_minor "$(image_evolution "$image")")" = "$wanted" ]; then
		return 0
	fi
	echo "gui-scenario: building image $image for Evolution $wanted"
	podman build --build-arg "UBUNTU=$base" -f "$ROOT/ci/gui-scenario/Containerfile" -t "$image" "$ROOT/ci" || exit 2
	if [ "$(evo_major_minor "$(image_evolution "$image")")" != "$wanted" ]; then
		echo "gui-scenario: $image does not have Evolution $wanted after a build from $base" >&2
		exit 2
	fi
}

# Print the host and the port of the URL $1.
host_and_port() {
	python3 -c '
import sys, urllib.parse
u = urllib.parse.urlsplit(sys.argv[1])
print(u.hostname, u.port or (443 if u.scheme == "https" else 80))
' "$1"
}

host=0
flatpak=0
live=0
locale=""
scale=""
geometry=""
while :; do
	case "${1-}" in
	--host) host=1 ;;
	--flatpak) host=1 flatpak=1 ;;
	--live) live=1 ;;
	--locale)
		shift
		locale="${1-}"
		[ -n "$locale" ] || usage
		;;
	--scale)
		shift
		scale="${1-}"
		[ -n "$scale" ] || usage
		;;
	--geometry)
		shift
		geometry="${1-}"
		case "$geometry" in
		[0-9]*x[0-9]*) ;;
		*) usage ;;
		esac
		;;
	*) break ;;
	esac
	shift
done
[ "$#" -gt 0 ] || usage
if [ -n "${GUI_SCENARIO_ASAN:-}" ] && [ ! -f "$GUI_SCENARIO_ASAN" ]; then
	echo "gui-scenario: GUI_SCENARIO_ASAN names no file: $GUI_SCENARIO_ASAN" >&2
	exit 2
fi
# The path of the ASan runtime in the container, and the directory of the
# bwrap wrapper (asan-bwrap.c) that the stage installs.
CONTAINER_ASAN=/usr/local/lib/gui-scenario-asan/libasan.so
ASAN_BIN=/usr/local/libexec/gui-scenario-asan

# Build the bwrap wrapper of an ASan run into directory $1.
build_asan_bwrap() {
	mkdir -p "$1" &&
		gcc -static -O2 -o "$1/bwrap" "$ROOT/ci/gui-scenario/asan-bwrap.c" || {
		echo "gui-scenario: GUI_SCENARIO_ASAN needs gcc and a static libc for asan-bwrap.c" >&2
		exit 2
	}
}
for scenario in "$@"; do
	[ -f "$SCENARIOS/$scenario.py" ] || usage
done
if [ "$live" -eq 1 ]; then
	: "${GUI_SCENARIO_JMAP_URL:?gui-scenario: --live needs GUI_SCENARIO_JMAP_URL, the real server's reachable address}"
	: "${GUI_SCENARIO_USER:?gui-scenario: --live needs GUI_SCENARIO_USER, a seeded account's address}"
	: "${GUI_SCENARIO_PASSWORD:?gui-scenario: --live needs GUI_SCENARIO_PASSWORD}"
fi

if [ "$host" -eq 0 ]; then
	mock="${GUI_SCENARIO_MOCKD:-$BUILD/cargo-target/release/jmap-mockd}"
	if [ ! -x "$mock" ]; then
		echo "gui-scenario: no jmap-mockd at $mock. Build the tree first." >&2
		exit 2
	fi
	prepare_image "$IMAGE"
	stage="$(mktemp -d)"
	trap 'rm -rf "$stage"' EXIT
	for component in "${COMPONENTS[@]}"; do
		DESTDIR="$stage" cmake --install "$BUILD" --component "$component" >/dev/null || exit 2
	done
	# A crash backtrace names the frames of our modules only from their own
	# symbols and line tables. debuginfo.py fetches debug info only for Evolution.
	while IFS= read -r -d '' module; do
		sections="$(readelf -S --wide "$module")" || exit 2
		if ! grep -q ' \.symtab ' <<<"$sections" || ! grep -q ' \.debug_line ' <<<"$sections"; then
			echo "gui-scenario: $module has no symbols or line tables; build without strip" >&2
			exit 2
		fi
	done < <(find "$stage" -name '*.so' -type f -print0)
	if [ -n "${GUI_SCENARIO_ASAN:-}" ]; then
		build_asan_bwrap "$stage$ASAN_BIN"
	fi
	mkdir -p "$ARTIFACTS"
	if [ "$live" -eq 1 ]; then
		# The real server is rarely on the dovecot-oracle bridge's subnet
		# (it is IPv6-only here, and that bridge has no IPv6 of its own).
		# pasta gives the container the routes of the runner, in a network
		# namespace of its own. A scenario can then bind port 53 for a DNS
		# stub; in the namespace of the host, a rootless container cannot.
		network_args=(--network pasta)
		# A server on the loopback of the host (ci/cyrus-oracle.sh) is not
		# in the namespace of the container. -T forwards its port to it.
		forwards=""
		for url in "$GUI_SCENARIO_JMAP_URL" ${GUI_SCENARIO_JMAP_URL_2:+"$GUI_SCENARIO_JMAP_URL_2"} \
			${GUI_SCENARIO_MAIL_IMAP_URL:+"$GUI_SCENARIO_MAIL_IMAP_URL"} \
			${GUI_SCENARIO_MAIL_SMTP_URL:+"$GUI_SCENARIO_MAIL_SMTP_URL"} \
			${GUI_SCENARIO_MAIL_IMAP_URL_2:+"$GUI_SCENARIO_MAIL_IMAP_URL_2"} \
			${GUI_SCENARIO_MAIL_SMTP_URL_2:+"$GUI_SCENARIO_MAIL_SMTP_URL_2"} \
			${GUI_SCENARIO_CALDAV_URL:+"$GUI_SCENARIO_CALDAV_URL"} \
			${GUI_SCENARIO_CALDAV_URL_2:+"$GUI_SCENARIO_CALDAV_URL_2"} \
			${GUI_SCENARIO_SMTP_URL:+"$GUI_SCENARIO_SMTP_URL"}; do
			read -r live_host live_port < <(host_and_port "$url")
			case "$live_host" in
			127.* | localhost | ::1)
				# CalDAV and JMAP of one server can share a port.
				case "$forwards," in *",-T,$live_port,"*) continue ;; esac
				if [ "$live_port" = "${GUI_SCENARIO_PORT:-8090}" ]; then
					echo "gui-scenario: the live server port $live_port is also GUI_SCENARIO_PORT; set a different GUI_SCENARIO_PORT" >&2
					exit 2
				fi
				forwards="$forwards,-T,$live_port"
				;;
			esac
		done
		[ -z "$forwards" ] || network_args=(--network "pasta:${forwards#,}")
	else
		if ! podman network exists "$DOVECOT_ORACLE_NETWORK" 2>/dev/null; then
			podman network create "$DOVECOT_ORACLE_NETWORK" >/dev/null || exit 2
		fi
		network_args=(--network "$DOVECOT_ORACLE_NETWORK")
	fi
	# A scenario against the IMAP oracle needs delivery done from here, on
	# the host: the inner container below has no podman of its own to reach
	# a sibling container's Maildir. The oracle itself must already be
	# running (`ci/dovecot-oracle.sh start`); this only seeds its mailbox.
	for scenario in "$@"; do
		fixture=""
		case "$scenario" in
		mail-imap-oracle-smoke) fixture="imap-oracle-smoke.eml" ;;
		mail-imap-vcard-photo-fetch) fixture="imap-vcard-photo.eml" ;;
		esac
		if [ -n "$fixture" ]; then
			if ! "$ROOT/ci/dovecot-oracle.sh" status >/dev/null 2>&1; then
				echo "gui-scenario: $scenario needs the IMAP oracle running first:" >&2
				echo "  ci/dovecot-oracle.sh start" >&2
				exit 2
			fi
			"$ROOT/ci/dovecot-oracle.sh" deliver \
				"$ROOT/ci/gui-scenario/fixtures/$fixture" || exit 2
		fi
	done
	live_env_args=()
	live_mount_args=()
	extra_flags=()
	# The upgrade scenarios install a released package. The host gets it from
	# the APT repository and checks the signature, because the container has
	# no CA certificates.
	for scenario in "$@"; do
		if [ "$scenario" = "upgrade-downgrade" ] || [ "$scenario" = "upgrade-downgrade-password" ]; then
			old_deb="$("$ROOT/ci/gui-scenario/fetch-release.sh" \
				"${GUI_SCENARIO_OLD_VERSION:-0.8.0}" "$ARTIFACTS/.release")" || exit 2
			live_mount_args+=(-v "$old_deb:/old-release/$(basename "$old_deb"):ro")
			live_env_args+=(-e GUI_SCENARIO_OLD_DEB="/old-release/$(basename "$old_deb")")
		fi
	done
	if [ "$live" -eq 1 ]; then
		# Bare -e: podman reads the value from this shell's own
		# environment. Never given a literal value here, so it never
		# appears in this script, in its argv or in any log it writes.
		live_env_args+=(-e GUI_SCENARIO_JMAP_URL -e GUI_SCENARIO_USER \
			-e GUI_SCENARIO_PASSWORD -e GUI_SCENARIO_STATE_FILE \
			-e GUI_SCENARIO_JMAP_URL_2 -e GUI_SCENARIO_USER_2 -e GUI_SCENARIO_PASSWORD_2 \
			-e GUI_SCENARIO_MAIL_IMAP_URL -e GUI_SCENARIO_MAIL_SMTP_URL \
			-e GUI_SCENARIO_MAIL_IMAP_URL_2 -e GUI_SCENARIO_MAIL_SMTP_URL_2 \
			-e GUI_SCENARIO_CALDAV_URL -e GUI_SCENARIO_CALDAV_URL_2 \
			-e GUI_SCENARIO_SMTP_URL -e GUI_SCENARIO_SMTP_USER -e GUI_SCENARIO_SMTP_PASSWORD \
			-e GUI_SCENARIO_COLLEAGUE_USER -e GUI_SCENARIO_COLLEAGUE_PASSWORD)
		extra_flags=(--live)
		# The state file is outside $ROOT (it holds a seeded account's
		# password, so it belongs next to the other harness secrets, not
		# in this tree), so the $ROOT bind mount below does not carry it
		# in on its own.
		if [ -n "${GUI_SCENARIO_STATE_FILE:-}" ]; then
			live_mount_args+=(-v "$GUI_SCENARIO_STATE_FILE:$GUI_SCENARIO_STATE_FILE:ro")
		fi
	fi
	if [ -n "${GUI_SCENARIO_SOAK_LOAD:-}" ]; then
		live_mount_args+=(-v "$GUI_SCENARIO_SOAK_LOAD:$GUI_SCENARIO_SOAK_LOAD:ro")
	fi
	if [ -n "${GUI_SCENARIO_ASAN:-}" ]; then
		live_mount_args+=(-v "$GUI_SCENARIO_ASAN:$CONTAINER_ASAN:ro")
		live_env_args+=(-e "GUI_SCENARIO_ASAN=$CONTAINER_ASAN")
	fi
	if [ -n "$locale" ]; then
		extra_flags+=(--locale "$locale")
	fi
	if [ -n "$scale" ]; then
		extra_flags+=(--scale "$scale")
	fi
	if [ -n "$geometry" ]; then
		extra_flags+=(--geometry "$geometry")
	fi
	# The container runs as root, so that it can install the stage. The trap
	# gives the artifacts back to the user of the host.
	podman run --rm --userns=keep-id -u 0 \
		"${network_args[@]}" \
		-v "$ROOT:$ROOT:Z" \
		-v "$stage:/stage:Z" \
		-v "$mock:/usr/local/bin/jmap-mockd:ro" \
		-v "$ARTIFACTS:$ARTIFACTS:Z" \
		"${live_mount_args[@]}" \
		-w "$ROOT" \
		-e HOST_UID="$(id -u)" \
		-e HOST_GID="$(id -g)" \
		-e GUI_SCENARIO_ARTIFACTS="$ARTIFACTS" \
		-e JMAP_MOCKD=/usr/local/bin/jmap-mockd \
		-e JMAP_LIVE_SERVER_IMAP_CONTAINER_HOST \
		-e JMAP_LIVE_SERVER_IMAP_CONTAINER_PORT \
		-e GUI_SCENARIO_KILLS \
		-e GUI_SCENARIO_SEED \
		-e GUI_SCENARIO_CASES \
		-e GUI_SCENARIO_BCC_ADDRESS \
		-e GUI_SCENARIO_SOAK_DURATION \
		-e GUI_SCENARIO_SOAK_INTERVAL \
		-e GUI_SCENARIO_SOAK_RATE \
		-e GUI_SCENARIO_SOAK_STALL_FAIL_MS \
		-e GUI_SCENARIO_SOAK_LOAD \
		-e GUI_SCENARIO_SOAK_FAULTS \
		-e GUI_SCENARIO_SCALE_STALL_FAIL_MS \
		-e GUI_SCENARIO_SCALE_SWITCHES \
		-e GUI_SCENARIO_SCALE_SEARCH \
		-e GUI_SCENARIO_IDLE_SECONDS \
		-e GUI_SCENARIO_DROP_SECONDS \
		-e GUI_SCENARIO_FREEZE_SECONDS \
		-e GUI_SCENARIO_LOG_LEVEL \
		-e EVOLUTION_JMAP_STALL_MS \
		-e GITHUB_ACTIONS \
		"${live_env_args[@]}" \
		"$IMAGE" \
		bash -c '
			trap '\''chown -R "$HOST_UID:$HOST_GID" "$GUI_SCENARIO_ARTIFACTS"'\'' EXIT
			# A preserved mode and owner on / makes the bwrap of the glycin image loader fail: its user namespace cannot map them.
			cp -a --no-preserve=ownership,mode /stage/. /
			GUI_SCENARIO_STAGE=/stage ci/gui-scenario/run.sh --host "$@"
		' run.sh "${extra_flags[@]}" "$@"
	exit $?
fi

MOCK_BIN="${JMAP_MOCKD:-$BUILD/cargo-target/release/jmap-mockd}"
DISPLAY_NUM="${GUI_SCENARIO_DISPLAY:-:96}"
MOCK_PORT="${GUI_SCENARIO_PORT:-8090}"
FLATPAK_APP=org.gnome.Evolution
if [ "$flatpak" -eq 1 ]; then
	if [ -n "${GUI_SCENARIO_ASAN:-}" ]; then
		echo "gui-scenario: --flatpak does not support GUI_SCENARIO_ASAN" >&2
		exit 2
	fi
	flatpak info --user "$FLATPAK_APP" >/dev/null || exit 2
	# The sandbox has a /tmp of its own, so the profile must be elsewhere.
	WORK="$(mktemp -d -p "$HOME")"
	# run.sh and the scenarios start "evolution".
	mkdir "$WORK/bin"
	printf '#!/bin/sh\nexec flatpak run --user %s "$@"\n' "$FLATPAK_APP" >"$WORK/bin/evolution"
	chmod 755 "$WORK/bin/evolution"
	PATH="$WORK/bin:$PATH"
	SANDBOX_RUNTIME="/run/user/$(id -u)"
	if [ -e "$SANDBOX_RUNTIME" ] && [ ! -L "$SANDBOX_RUNTIME" ]; then
		echo "gui-scenario: --flatpak needs the path $SANDBOX_RUNTIME for a link" >&2
		exit 2
	fi
	mkdir -p /run/user
else
	WORK="$(mktemp -d)"
fi
if [ -n "${GUI_SCENARIO_ASAN:-}" ]; then
	if [ -f "$ASAN_BIN/bwrap" ]; then
		# The container copies the stage without its modes.
		chmod 755 "$ASAN_BIN/bwrap" || exit 2
	else
		ASAN_BIN="$WORK/asan-bin"
		build_asan_bwrap "$ASAN_BIN"
	fi
	PATH="$ASAN_BIN:$PATH"
fi


PIDS=()
# The runtime directory of the scenario that runs now. Only the keyring
# daemon needs it: see reap_keyring.
KEYRING_RUNTIME=""
cleanup() {
	local pid killer
	# The EDS services stay in the sandbox after Evolution ends.
	if [ "$flatpak" -eq 1 ] && [ -n "$KEYRING_RUNTIME" ]; then
		XDG_RUNTIME_DIR="$KEYRING_RUNTIME" flatpak kill "$FLATPAK_APP" 2>/dev/null
	fi
	for pid in "${PIDS[@]}"; do
		# gdb is a tracked PID with Evolution as its own child,
		# not a grandchild of this script; killing gdb alone would leave it
		# running.
		pkill -P "$pid" 2>/dev/null
		# A child that a scenario stopped gets SIGTERM only after SIGCONT.
		pkill -CONT -P "$pid" 2>/dev/null
		kill "$pid" 2>/dev/null
	done
	# gdb 17 can wait forever on an Evolution that starts a thread while it
	# exits, and SIGTERM does not stop that wait. After the grace time, send
	# SIGKILL to each tracked process that still runs, and to its children.
	if [ "${#PIDS[@]}" -gt 0 ]; then
		(
			sleep "${GUI_SCENARIO_CLEANUP_GRACE:-30}" || exit 0
			for pid in "${PIDS[@]}"; do
				kill -0 "$pid" 2>/dev/null || continue
				echo "gui-scenario: process $pid still runs after cleanup; sending SIGKILL" >&2
				pkill -KILL -P "$pid" 2>/dev/null
				kill -KILL "$pid" 2>/dev/null
			done
		) &
		killer=$!
		wait "${PIDS[@]}" 2>/dev/null
		pkill -P "$killer" 2>/dev/null
		kill "$killer" 2>/dev/null
	fi
	wait 2>/dev/null
	PIDS=()
	reap_keyring
}

# Stop the keyring daemon of this scenario.
#
# `--daemonize` detaches it, so it is not in PIDS and it stays alive after the
# session bus stops. Find it by the XDG_RUNTIME_DIR of the scenario, which is
# a new temporary directory that no other process has. jmap-functional's own
# session (rust/crates/jmap-functional/src/lib.rs) does the same.
reap_keyring() {
	local pid environment
	[ -n "$KEYRING_RUNTIME" ] || return 0
	for pid in $(pgrep -x gnome-keyring-daemon 2>/dev/null); do
		environment="$(tr '\0' '\n' <"/proc/$pid/environ" 2>/dev/null)"
		if printf '%s\n' "$environment" | grep -qxF "XDG_RUNTIME_DIR=$KEYRING_RUNTIME"; then
			kill "$pid" 2>/dev/null
		fi
	done
	KEYRING_RUNTIME=""
}
trap 'cleanup; rm -rf "$WORK"' EXIT

# An application gives each AT-SPI client a socket of its own in its runtime
# directory. In the Flatpak, that directory is in the sandbox. Without the
# socket, all clients share one connection, and an action that opens a modal
# dialog blocks it. So link the directory of the newest Evolution.
link_sandbox_runtime() {
	local pid last=""
	while sleep 0.1; do
		pid="$(pgrep -n -x evolution.bin)" || continue
		[ "$pid" != "$last" ] || continue
		ln -sfn "/proc/$pid/root$SANDBOX_RUNTIME" "$SANDBOX_RUNTIME"
		last="$pid"
	done
}

dump_atspi_tree() {
	python3 -c '
import pyatspi

def walk(acc, depth=0):
    if acc is None or depth > 25:
        return
    try:
        line = f"{acc.getRoleName()}: {acc.name!r}"
        try:
            text = acc.queryText()
            line += f" text={text.getText(0, text.characterCount)!r}"
        except NotImplementedError:
            pass
        states = sorted(
            pyatspi.STATE_VALUE_TO_NAME.get(int(state), str(state))
            for state in acc.getState().getStates()
        )
        line += f" states={states}"
        print("  " * depth + line)
    except Exception as error:
        print("  " * depth + f"<error {error}>")
        return
    for i in range(acc.childCount):
        walk(acc.getChildAtIndex(i), depth + 1)

desktop = pyatspi.Registry.getDesktop(0)
for i in range(desktop.childCount):
    walk(desktop.getChildAtIndex(i))
'
}

# Run one scenario in a new profile, display, D-Bus session and mock.
# An upgrade scenario ends with the released package installed. Remove it and
# install the stage again, so that the next scenario tests this build.
# GUI_SCENARIO_STAGE is set only in the container, which runs as root.
restore_stage() {
	[ -n "${GUI_SCENARIO_STAGE:-}" ] || return 0
	dpkg-query -W -f='${Status}' evolution-jmap 2>/dev/null | grep -q ' installed$' || return 0
	echo "gui-scenario: removing the released package, installing this build again"
	dpkg -r evolution-jmap >/dev/null || return 1
	cp -a --no-preserve=ownership,mode "$GUI_SCENARIO_STAGE/." /
}

# Fill the session_env of the caller for instance $1 (0 is the first),
# named $2 (empty when the scenario has one instance), with the artifacts in
# $3 and the profile in $4. Instance N > 0 has its own display and port, and
# in --live mode reads GUI_SCENARIO_JMAP_URL_<N+1>, _USER_<N+1> and
# _PASSWORD_<N+1>.
instance_env() {
	local index="$1" instance="$2" out="$3" run_dir="$4" suffix=""
	[ "$index" -eq 0 ] || suffix="_$((index + 1))"
	local user_var="GUI_SCENARIO_USER$suffix" password_var="GUI_SCENARIO_PASSWORD$suffix"
	local imap_var="GUI_SCENARIO_MAIL_IMAP_URL$suffix" smtp_var="GUI_SCENARIO_MAIL_SMTP_URL$suffix"
	local caldav_var="GUI_SCENARIO_CALDAV_URL$suffix"
	local port=$((MOCK_PORT + 100 * index)) profile="$run_dir" process=evolution
	if [ "$flatpak" -eq 1 ]; then
		# The directories that the sandbox uses for the XDG base directories.
		profile="$run_dir/home/.var/app/$FLATPAK_APP"
		process=evolution.bin
	fi
	session_env=(
		env -i
		PATH="$PATH"
		HOME="$run_dir/home"
		XDG_CONFIG_HOME="$profile/config"
		XDG_DATA_HOME="$profile/data"
		XDG_CACHE_HOME="$profile/cache"
		XDG_RUNTIME_DIR="$run_dir/runtime"
		DISPLAY=":$((${DISPLAY_NUM#:} + 10 * index))"
		LANG="${locale:-C}"
		LC_ALL="${locale:-C}"
		NO_AT_BRIDGE=0
		EVOLUTION_JMAP_LOG="${GUI_SCENARIO_LOG_LEVEL:-trace}"
		EVOLUTION_JMAP_STALL_MS="${EVOLUTION_JMAP_STALL_MS:-}"
		PYTHONPATH="$ROOT/ci/gui-scenario"
		PYTHONDONTWRITEBYTECODE=1
		GUI_SCENARIO_LOCALE="$locale"
		GUI_SCENARIO_SCALE="$scale"
		GUI_SCENARIO_GEOMETRY="${geometry:-1280x1024}"
		GUI_SCENARIO_ARTIFACTS="$out"
		GUI_SCENARIO_SOURCES="$profile/config/evolution/sources"
		GUI_SCENARIO_EVOLUTION_PROCESS="$process"
		GUI_SCENARIO_MOCK_PORT="$port"
		GUI_SCENARIO_JMAP_URL="http://127.0.0.1:$port"
		GUI_SCENARIO_IMAP_HOST="${JMAP_LIVE_SERVER_IMAP_CONTAINER_HOST:-}"
		GUI_SCENARIO_IMAP_PORT="${JMAP_LIVE_SERVER_IMAP_CONTAINER_PORT:-}"
		GUI_SCENARIO_USER="${!user_var:-}"
		GUI_SCENARIO_PASSWORD="${!password_var:-}"
		GUI_SCENARIO_MAIL_IMAP_URL="${!imap_var:-}"
		GUI_SCENARIO_MAIL_SMTP_URL="${!smtp_var:-}"
		GUI_SCENARIO_CALDAV_URL="${!caldav_var:-}"
		GUI_SCENARIO_INSTANCE="$instance"
		GUI_SCENARIO_INSTANCES="$instance_list"
		GUI_SCENARIO_SIGNALS="$signals"
		GUI_SCENARIO_STATE_FILE="${GUI_SCENARIO_STATE_FILE:-}"
		GUI_SCENARIO_KILLS="${GUI_SCENARIO_KILLS:-}"
		GUI_SCENARIO_SEED="${GUI_SCENARIO_SEED:-}"
		GUI_SCENARIO_CASES="${GUI_SCENARIO_CASES:-}"
		GUI_SCENARIO_BCC_ADDRESS="${GUI_SCENARIO_BCC_ADDRESS:-}"
		GUI_SCENARIO_SOAK_DURATION="${GUI_SCENARIO_SOAK_DURATION:-}"
		GUI_SCENARIO_SOAK_INTERVAL="${GUI_SCENARIO_SOAK_INTERVAL:-}"
		GUI_SCENARIO_SOAK_RATE="${GUI_SCENARIO_SOAK_RATE:-}"
		GUI_SCENARIO_SOAK_STALL_FAIL_MS="${GUI_SCENARIO_SOAK_STALL_FAIL_MS:-}"
		GUI_SCENARIO_SOAK_LOAD="${GUI_SCENARIO_SOAK_LOAD:-}"
		GUI_SCENARIO_OLD_DEB="${GUI_SCENARIO_OLD_DEB:-}"
		GUI_SCENARIO_SOAK_FAULTS="${GUI_SCENARIO_SOAK_FAULTS:-}"
		GUI_SCENARIO_SCALE_STALL_FAIL_MS="${GUI_SCENARIO_SCALE_STALL_FAIL_MS:-}"
		GUI_SCENARIO_SCALE_SWITCHES="${GUI_SCENARIO_SCALE_SWITCHES:-}"
		GUI_SCENARIO_SCALE_SEARCH="${GUI_SCENARIO_SCALE_SEARCH:-}"
		GUI_SCENARIO_IDLE_SECONDS="${GUI_SCENARIO_IDLE_SECONDS:-}"
		GUI_SCENARIO_DROP_SECONDS="${GUI_SCENARIO_DROP_SECONDS:-}"
		GUI_SCENARIO_FREEZE_SECONDS="${GUI_SCENARIO_FREEZE_SECONDS:-}"
		GUI_SCENARIO_SMTP_URL="${GUI_SCENARIO_SMTP_URL:-}"
		GUI_SCENARIO_SMTP_USER="${GUI_SCENARIO_SMTP_USER:-}"
		GUI_SCENARIO_SMTP_PASSWORD="${GUI_SCENARIO_SMTP_PASSWORD:-}"
		GUI_SCENARIO_COLLEAGUE_USER="${GUI_SCENARIO_COLLEAGUE_USER:-}"
		GUI_SCENARIO_COLLEAGUE_PASSWORD="${GUI_SCENARIO_COLLEAGUE_PASSWORD:-}"
		JMAP_LIVE_SERVER_REBASE_URLS="$live"
	)
	[ "$flatpak" -eq 0 ] || session_env+=(FLATPAK_USER_DIR="${FLATPAK_USER_DIR:-$HOME/.local/share/flatpak}")
}

# Run one scenario. A scenario that names instances (see scenario.py's
# main) runs one Evolution for each, at the same time, each with its own
# profile, display, D-Bus session, EDS and mock or relay. Their run steps
# meet through the files in $GUI_SCENARIO_SIGNALS.
run_scenario() {
	local name="$1"
	restore_stage || return 1
	local instance_list="" signals="" session_env=() config
	rm -rf "${ARTIFACTS:?}/$name"
	instance_env 0 "" "$ARTIFACTS/$name" "$WORK/$name"
	mapfile -t config < <("${session_env[@]}" python3 "$SCENARIOS/$name.py" config)
	if [[ "${config[0]:-}" != instances=* ]]; then
		run_instance "$name" 0 "" "$ARTIFACTS/$name" "$WORK/$name"
		return
	fi
	local instances pids=() index verdict=0
	instance_list="${config[0]#instances=}"
	IFS=, read -ra instances <<<"$instance_list"
	signals="$ARTIFACTS/$name/signals"
	mkdir -p "$signals"
	for index in "${!instances[@]}"; do
		run_instance "$name" "$index" "${instances[index]}" \
			"$ARTIFACTS/$name/${instances[index]}" "$WORK/$name/${instances[index]}" &
		pids+=($!)
	done
	for index in "${!pids[@]}"; do
		wait "${pids[index]}" || verdict=1
	done
	for index in "${!instances[@]}"; do
		sed "s/^/  ${instances[index]}: /" "$ARTIFACTS/$name/${instances[index]}/transcript.txt"
	done
	return "$verdict"
}

# Run instance $3 (number $2) of scenario $1 with the artifacts in $4 and the
# profile in $5.
run_instance() {
	local name="$1" index="$2" instance="$3" out="$4" run_dir="$5"
	rm -rf "$out"
	mkdir -p "$out" "$run_dir"/{home,runtime}
	chmod 700 "$run_dir/runtime"

	local session_env=()
	instance_env "$index" "$instance" "$out" "$run_dir"
	"${session_env[@]}" sh -c 'mkdir -p "$GUI_SCENARIO_SOURCES" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"'
	local display=":$((${DISPLAY_NUM#:} + 10 * index))" port=$((MOCK_PORT + 100 * index))

	# The scenario names the Evolution component to start and the arguments of
	# the mock. In --live mode there is no mock to configure, and the config
	# step's own extra lines (jmap-mockd's own arguments) are unused.
	local config component live_host live_port url_var="GUI_SCENARIO_JMAP_URL"
	mapfile -t config < <("${session_env[@]}" python3 "$SCENARIOS/$name.py" config)
	component="${config[0]:-mail}"

	if [ "$live" -eq 1 ]; then
		[ "$index" -eq 0 ] || url_var="GUI_SCENARIO_JMAP_URL_$((index + 1))"
		if [ -z "${!url_var:-}" ]; then
			echo "gui-scenario: --live needs $url_var for instance $instance" >"$out/transcript.txt"
			[ -z "$instance" ] || echo 2 >"$signals/.ended-$instance"
			return 2
		fi
		read -r live_host live_port < <(host_and_port "${!url_var}")
		python3 "$ROOT/ci/gui-scenario/live_proxy.py" "$port" "$live_host" "$live_port" \
			"$out/transport.json" "$out/relay-drop" >"$out/mock.log" 2>&1 &
	else
		"$MOCK_BIN" --port "$port" "${config[@]:1}" >"$out/mock.log" 2>&1 &
	fi
	PIDS+=($!)
	Xvfb "$display" -screen 0 "${geometry:-1280x1024}x24" >"$run_dir/xvfb.log" 2>&1 &
	PIDS+=($!)

	# The setup step writes the sources and the server state before Evolution
	# starts. It also waits for the mock and the display.
	local verdict=0
	"${session_env[@]}" python3 "$SCENARIOS/$name.py" setup \
		>"$out/transcript.txt" 2>&1 || verdict=$?

	if [ "$verdict" -eq 0 ]; then
		# Without --fork, the services that D-Bus starts (the registry and the
		# factories) keep the standard error of the daemon, so their log goes
		# to dbus.log.
		# In the Flatpak, these services run in the sandbox of Evolution and
		# write to its standard error.
		: >"$out/evolution.log"
		[ "$flatpak" -eq 0 ] || ln -s evolution.log "$out/dbus.log"
		"${session_env[@]}" dbus-daemon --session --nofork --print-address=3 \
			3>"$run_dir/dbus-address" >>"$out/dbus.log" 2>&1 &
		PIDS+=($!)
		local tries
		for tries in $(seq 100); do
			[ -s "$run_dir/dbus-address" ] && break
			sleep 0.1
		done
		session_env+=(DBUS_SESSION_BUS_ADDRESS="$(cat "$run_dir/dbus-address")")

		# at-spi2-registryd synthesizes input on the display, so the
		# activation environment needs DISPLAY. A window manager gives the
		# windows a position and the keyboard focus.
		# Only Evolution and the services that D-Bus starts get the ASan
		# runtime, not the tools of this script.
		local asan_env=() gdb_asan=()
		if [ -n "${GUI_SCENARIO_ASAN:-}" ]; then
			asan_env=(LD_PRELOAD="$GUI_SCENARIO_ASAN" ASAN_OPTIONS="detect_leaks=0:log_path=$out/asan")
			local setting
			for setting in "${asan_env[@]}"; do
				gdb_asan+=(-iex "set environment $setting")
			done
		fi
		"${session_env[@]}" dbus-update-activation-environment DISPLAY EVOLUTION_JMAP_LOG \
			EVOLUTION_JMAP_STALL_MS JMAP_LIVE_SERVER_REBASE_URLS "${asan_env[@]}"

		# A scenario account with a user name needs a secret store: EDS and
		# Evolution keep a password in `org.freedesktop.secrets`, not in the
		# account file. D-Bus activates gnome-keyring-daemon for that name,
		# but the daemon then shows a GTK unlock prompt, which fails on this
		# display. So unlock a new login keyring with the empty password
		# first, as jmap-functional's session does.
		KEYRING_RUNTIME="$run_dir/runtime"
		if ! "${session_env[@]}" sh -c \
			"printf '\n' | gnome-keyring-daemon --daemonize --unlock --components=secrets" \
			>"$run_dir/keyring.log" 2>&1; then
			{
				echo "gui-scenario: gnome-keyring-daemon --unlock failed."
				echo "gui-scenario: is gnome-keyring installed? EDS asks it for every password."
				cat "$run_dir/keyring.log"
			} >>"$out/transcript.txt"
			verdict=1
		fi

		"${session_env[@]}" gsettings set org.gnome.desktop.interface toolkit-accessibility true
		# The Flatpak has its own settings and schemas.
		local evolution_settings=("${session_env[@]}" gsettings)
		[ "$flatpak" -eq 0 ] ||
			evolution_settings=("${session_env[@]}" flatpak run --user --command=gsettings "$FLATPAK_APP")
		if [ -n "$scale" ]; then
			"${session_env[@]}" gsettings set org.gnome.desktop.interface \
				text-scaling-factor "$(python3 -c "print($scale / 100)")"
		fi
		# A maximized window shows the full folder tree and message list on the
		# screenshots.
		"${evolution_settings[@]}" set \
			org.gnome.evolution.window:/org/gnome/evolution/shell/window/ maximized true
		# A scenario's account can be contacts/calendars-only, with no mail
		# account; Evolution then shows its first-run "Welcome" assistant
		# (modules/startup-wizard checks for a mail account specifically),
		# a real top-level window that can swallow a synthetic click meant
		# for the window underneath. No scenario tests that assistant.
		"${evolution_settings[@]}" set org.gnome.evolution.mail show-startup-wizard false
		# The Flatpak shows this dialog over the main window.
		"${evolution_settings[@]}" set org.gnome.evolution.mail prompt-check-if-default-mailer false
		if [ "$component" = "calendar" ]; then
			# The event/task/memo editor hides its Categories field by
			# default; show it so a scenario can reach it.
			"${evolution_settings[@]}" set \
				org.gnome.evolution.calendar editor-show-categories true
		fi
		if [ "$name" = "mail-flags-server-push" ] || [ "$name" = "offline-replay-transport-error" ]; then
			# Evolution marks the message the list cursor rests on as read
			# after a timeout (1.5s by default, mark-seen), on its own, with
			# no explicit user action. mail-flags-server-push asserts on a
			# server-driven read/unread change alone, so that timer would
			# race its own assertions; offline-replay-transport-error's
			# fault proxy breaks the first Email/set call it sees, and an
			# unrelated mark-seen keyword sync must not be the one that
			# consumes it. Turn it off for these scenarios only. Other
			# scenarios check read/unread through an explicit Message/Mark
			# As action and rely on mark-seen staying on.
			"${evolution_settings[@]}" set org.gnome.evolution.mail mark-seen false
		fi
		if [ "$name" = "mail-vcard-photo-fetch-remote-content" ]; then
			# This scenario measures a sender-supplied vCard photo URL with
			# the user's "Load remote content" setting already on, so it
			# must be set before Evolution starts: flipping it live while a
			# message is open makes Evolution reformat that message on its
			# own, which is not a clean measurement.
			"${evolution_settings[@]}" set \
				org.gnome.evolution.mail image-loading-policy always
		fi
		"${session_env[@]}" openbox >"$run_dir/openbox.log" 2>&1 &
		PIDS+=($!)

		local recording="$run_dir/recording.mp4"
		# The default preset takes 650 MB for each scenario, this one 100 MB.
		ffmpeg -f x11grab -video_size "${geometry:-1280x1024}" -framerate 5 -i "$display" \
			-preset ultrafast -threads 1 -y "$recording" >"$run_dir/ffmpeg.log" 2>&1 &
		local rec_pid=$!

		# Runs under gdb so a fatal signal leaves a backtrace in evolution.log
		# instead of a silent crash. gdb is the backgrounded
		# process, so cleanup's pkill -P reaches Evolution, its direct child.
		if [ "$flatpak" -eq 1 ]; then
			link_sandbox_runtime &
			PIDS+=($!)
		fi
		local debugger=(gdb -q --batch
			-iex "python import sys; sys.path.insert(0, '$ROOT/ci/gui-scenario')"
			"${gdb_asan[@]}"
			-x "$ROOT/ci/gui-scenario/evolution.gdb"
			--args)
		[ "$flatpak" -eq 0 ] || debugger=()
		"${session_env[@]}" "${debugger[@]}" evolution -c "$component" --force-online \
			>>"$out/evolution.log" 2>&1 &
		PIDS+=($!)

		"${session_env[@]}" python3 "$SCENARIOS/$name.py" run \
			>>"$out/transcript.txt" 2>&1 || verdict=$?

		# SIGINT lets ffmpeg write the index, so the file stays playable.
		kill -INT "$rec_pid" 2>/dev/null
		wait "$rec_pid" 2>/dev/null
		if [ "$verdict" -ne 0 ]; then
			"${session_env[@]}" import -window root "$out/failure.png" 2>/dev/null
			"${session_env[@]}" bash -c "$(declare -f dump_atspi_tree); dump_atspi_tree" \
				>"$out/atspi-tree.txt" 2>&1
			cp "$recording" "$out/recording.mp4" 2>/dev/null
		fi
	fi

	[ -z "$instance" ] || echo "$verdict" >"$signals/.ended-$instance"
	cleanup
	local report
	for report in "$out"/asan.*; do
		[ -f "$report" ] || continue
		echo "gui-scenario: AddressSanitizer report in $report:" >>"$out/transcript.txt"
		head -n 40 "$report" >>"$out/transcript.txt"
		verdict=1
	done
	[ -n "$instance" ] || sed 's/^/  /' "$out/transcript.txt"
	return "$verdict"
}

failed=()
for scenario in "$@"; do
	echo "gui-scenario: $scenario"
	if run_scenario "$scenario"; then
		echo "gui-scenario: $scenario passed"
	else
		echo "gui-scenario: $scenario FAILED; see $ARTIFACTS/$scenario"
		# Only the annotations of a run are public. Name the scenario there.
		[ "${GITHUB_ACTIONS:-}" != true ] ||
			python3 "$ROOT/ci/gui-scenario/failure_note.py" "$scenario" "$ARTIFACTS/$scenario"
		failed+=("$scenario")
	fi
done

if [ "${#failed[@]}" -gt 0 ]; then
	echo "gui-scenario: failed: ${failed[*]}"
	exit 1
fi
echo "gui-scenario: all passed"
