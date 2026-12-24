#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# This script runs a soak test: the real Evolution, with the jmap provider of
# the build tree, against a real JMAP server for a long time. A load generator
# changes the account on the server, and the GUI scenario
# ci/gui-scenario/scenarios/soak.py reads mail in Evolution at the same time.
# The scenario records stalls of the main loop, RSS and open descriptors at
# each interval. At the end, it compares the caches of mail, contacts and
# events with the server.
#
# Usage: ci/soak.sh [--duration TIME] [--interval TIME] [--rate N]
# TIME is a number of seconds, or a number with the suffix s, m or h.
#   --duration  the time of the load (default: 24h)
#   --interval  the time between two samples (default: 10m)
#   --rate      the server changes per second (default: 1.0)
#
# Environment:
#   GUI_SCENARIO_JMAP_URL, GUI_SCENARIO_USER, GUI_SCENARIO_PASSWORD
#       The server and an account for this run only. The load changes and
#       deletes the mail of this account. Never use an account of a person.
#   SOAK_LOAD_PY      The load generator, soak-load.py (required).
#   SOAK_FAULTS       Faults to inject, for example "drop@20m:90s,stop@60m:150s": the
#       kind, @, the start after the load begins, :, the length. "drop" makes the
#       relay discard all traffic of Evolution. "stop" sends SIGSTOP, then SIGCONT,
#       to the processes that hold a connection to the server (default: none).
#   SOAK_STALL_MS     The watchdog limit in ms (default: 200).
#   SOAK_STALL_FAIL_MS  A longer stall fails the run (default: 1000).
#   GUI_SCENARIO_SEED   Repeats a run. The transcript prints the seed.
#   GUI_SCENARIO_ASAN   An ASan runtime to preload, for a build tree with
#       -DEVOLUTION_JMAP_SANITIZER=address (see docs/gui-scenario-tests.md).
#   GUI_SCENARIO_BUILD, GUI_SCENARIO_ARTIFACTS  As for ci/gui-scenario/run.sh.
#
# The results are in $GUI_SCENARIO_ARTIFACTS/soak/ (default
# build/gui-scenario/soak/): soak-samples.csv, soak-summary.json,
# soak-load.jsonl, transport.json (the requests per transport, counted by
# the relay), the transcript and the logs.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

usage() {
	echo "usage: ci/soak.sh [--duration TIME] [--interval TIME] [--rate N]" >&2
	exit 2
}

# Print TIME in seconds.
seconds() {
	case "$1" in
	*h) echo $((${1%h} * 3600)) ;;
	*m) echo $((${1%m} * 60)) ;;
	*s) echo "${1%s}" ;;
	*) echo "$1" ;;
	esac
}

duration=24h
interval=10m
rate=1.0
while [ "$#" -gt 0 ]; do
	case "$1" in
	--duration) duration="${2-}" ;;
	--interval) interval="${2-}" ;;
	--rate) rate="${2-}" ;;
	*) usage ;;
	esac
	[ -n "${2-}" ] || usage
	shift 2
done
for value in "$duration" "$interval"; do
	[[ "$value" =~ ^[0-9]+[smh]?$ ]] || usage
done
[[ "$rate" =~ ^[0-9]+(\.[0-9]+)?$ ]] || usage

: "${GUI_SCENARIO_JMAP_URL:?soak: set GUI_SCENARIO_JMAP_URL to the server}"
: "${GUI_SCENARIO_USER:?soak: set GUI_SCENARIO_USER to an account for this run only}"
: "${GUI_SCENARIO_PASSWORD:?soak: set GUI_SCENARIO_PASSWORD}"
: "${SOAK_LOAD_PY:?soak: set SOAK_LOAD_PY to the path of soak-load.py}"
if [ ! -f "$SOAK_LOAD_PY" ]; then
	echo "soak: no load generator at $SOAK_LOAD_PY" >&2
	exit 2
fi

export GUI_SCENARIO_JMAP_URL GUI_SCENARIO_USER GUI_SCENARIO_PASSWORD
GUI_SCENARIO_SOAK_DURATION="$(seconds "$duration")"
GUI_SCENARIO_SOAK_INTERVAL="$(seconds "$interval")"
GUI_SCENARIO_SOAK_RATE="$rate"
GUI_SCENARIO_SOAK_FAULTS="${SOAK_FAULTS-}"
GUI_SCENARIO_SOAK_STALL_FAIL_MS="${SOAK_STALL_FAIL_MS:-1000}"
GUI_SCENARIO_SOAK_LOAD="$(realpath "$SOAK_LOAD_PY")"
EVOLUTION_JMAP_STALL_MS="${SOAK_STALL_MS:-200}"
# A trace log of 24 hours fills the disk. The scenario needs the debug lines
# of the JMAP calls.
GUI_SCENARIO_LOG_LEVEL="${GUI_SCENARIO_LOG_LEVEL:-debug}"
export GUI_SCENARIO_SOAK_DURATION GUI_SCENARIO_SOAK_INTERVAL GUI_SCENARIO_SOAK_RATE GUI_SCENARIO_SOAK_FAULTS \
	GUI_SCENARIO_SOAK_STALL_FAIL_MS GUI_SCENARIO_SOAK_LOAD EVOLUTION_JMAP_STALL_MS \
	GUI_SCENARIO_LOG_LEVEL

exec "$ROOT/ci/gui-scenario/run.sh" --live soak
