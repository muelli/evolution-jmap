#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Two Stalwart servers that send each other mail, and no mail to anyone else.
#
# Usage: sudo ci/two-server-lab.sh up|down|reset|test|status|mail-matrix|invite-matrix|sharing-matrix|mixed-matrix
#
#   up      start the lab; the first start creates the servers and accounts
#   down    remove the containers and networks; keep the state directory
#   reset   down, delete the state directory, then up
#   test    alice@a.test to bob@b.test over SMTP, and the outbound block
#   status  list the containers and the client ports
#   mail-matrix [case...]  mail cases between the servers (docs/two-server-lab.md)
#   invite-matrix          iMIP and server scheduling cases; needs LAB_CAL_AGENT
#   sharing-matrix [case...]  delegation and sharing cases; needs LAB_CAL_AGENT
#   mixed-matrix [case...]    mail and invite cases, bob on IMAP, SMTP, CalDAV, CardDAV
#
# Servers mail.a.test (alice, dave) and mail.b.test (bob, carol) and a DNS
# stub sit on an internal Docker network without a route out. An nginx
# container publishes the client ports on all host addresses (LAB_BIND
# limits them to one). The passwords are in
# $LAB_STATE/passwords (root only), one "name=password" line each; "admin-a"
# and "admin-b" are the admin accounts (user name "admin").
#
# Run as root on a Docker host. Needs docker, iptables and python3.
#
# LAB_ENGINE=podman runs the lab in rootless podman instead, with no root and
# no iptables: the internal network has no route out, which `test` checks.
# The state directory is then $XDG_STATE_HOME/two-server-lab.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LAB_PY="$ROOT/ci/two-server-lab/lab.py"

ENGINE="${LAB_ENGINE:-docker}"
case "$ENGINE" in
docker | podman) ;;
*) echo "two-server-lab: LAB_ENGINE must be docker or podman, not '$ENGINE'" >&2; exit 1 ;;
esac
P="${LAB_PREFIX:-twolab}"
STALWART_IMAGE="${LAB_STALWART_IMAGE:-docker.io/stalwartlabs/stalwart:v1.2.3}"
DNS_IMAGE="${LAB_DNS_IMAGE:-docker.io/coredns/coredns:1.12.1}"
EDGE_IMAGE="${LAB_EDGE_IMAGE:-docker.io/library/nginx:1.27.5-alpine}"
PROBE_IMAGE="${LAB_PROBE_IMAGE:-docker.io/library/busybox:1.37.0}"
if [ "$ENGINE" = podman ]; then
	export LAB_STATE="${LAB_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/two-server-lab}"
else
	export LAB_STATE="${LAB_STATE:-/var/lib/two-server-lab}"
fi
LAB_BIND="${LAB_BIND:-}"
export LAB_CLIENT_HOST="${LAB_BIND:-127.0.0.1}"
SUBNET="${LAB_SUBNET:-172.30.53}"
IP_DNS="$SUBNET.53"
IP_EDGE="$SUBNET.2"
declare -A IP=([a]="$SUBNET.10" [b]="$SUBNET.20")
# Host port = base + offset; the offsets follow the container ports below.
declare -A BASE=([a]="${LAB_A_PORT_BASE:-18400}" [b]="${LAB_B_PORT_BASE:-18500}")
declare -A OFFSET=([8080]=80 [443]=43 [587]=87 [465]=65 [143]=14 [993]=93 [80]=8)
DNS_PORT="${LAB_DNS_PORT:-18453}"
export LAB_B_MAX_SIZE="${LAB_B_MAX_SIZE:-41943040}"
export LAB_A_HTTP=$((BASE[a] + 80)) LAB_B_HTTP=$((BASE[b] + 80))
export LAB_A_PORT_BASE="${BASE[a]}" LAB_B_PORT_BASE="${BASE[b]}"
declare -A USERS=([a]="alice dave" [b]="bob carol")
NET="$P-net"
# The podman DNS on a network drops MX answers; the lab has its own DNS stub.
DNS_OFF=""
[ "$ENGINE" = podman ] && DNS_OFF=--disable-dns
EDGE_NET="$P-edge"

log() { printf 'two-server-lab: %s\n' "$*"; }
die() { log "$*" >&2; exit 1; }
lab_py() { python3 "$LAB_PY" "$@"; }
docker() { command "$ENGINE" "$@"; }
need_root() { [ "$ENGINE" = podman ] || [ "$(id -u)" = 0 ] || die "run as root, or set LAB_ENGINE=podman"; }
running() { [ "$(docker inspect -f '{{.State.Running}}' "$1" 2>/dev/null)" = true ]; }

write_zones() {
	local d="$LAB_STATE/dns" s
	mkdir -p "$d"
	for s in a b; do
		cat >"$d/$s.test.zone" <<EOF
\$ORIGIN $s.test.
\$TTL 60
@ IN SOA ns.$s.test. hostmaster.$s.test. 1 3600 600 86400 60
@ IN NS ns.$s.test.
ns IN A $IP_DNS
mail IN A ${IP[$s]}
@ IN MX 10 mail.$s.test.
@ IN TXT "v=spf1 mx -all"
mail IN TXT "v=spf1 a -all"
_dmarc IN TXT "v=DMARC1; p=none"
autoconfig IN CNAME mail.$s.test.
autodiscover IN CNAME mail.$s.test.
_jmap._tcp IN SRV 0 1 443 mail.$s.test.
_submission._tcp IN SRV 0 1 587 mail.$s.test.
_submissions._tcp IN SRV 0 1 465 mail.$s.test.
_imap._tcp IN SRV 0 1 143 mail.$s.test.
_imaps._tcp IN SRV 0 1 993 mail.$s.test.
_caldav._tcp IN SRV 0 1 8080 mail.$s.test.
_caldavs._tcp IN SRV 0 1 443 mail.$s.test.
_carddav._tcp IN SRV 0 1 8080 mail.$s.test.
_carddavs._tcp IN SRV 0 1 443 mail.$s.test.
_autodiscover._tcp IN SRV 0 1 443 mail.$s.test.
EOF
	done
	local rev
	rev="$(echo "$SUBNET" | awk -F. '{print $3"."$2"."$1}').in-addr.arpa"
	cat >"$d/reverse.zone" <<EOF
\$ORIGIN $rev.
\$TTL 60
@ IN SOA ns.a.test. hostmaster.a.test. 1 3600 600 86400 60
@ IN NS ns.a.test.
${IP[a]##*.} IN PTR mail.a.test.
${IP[b]##*.} IN PTR mail.b.test.
EOF
	# A domain with its mail server on the internet, for the outbound test.
	cat >"$d/internet.test.zone" <<EOF
\$ORIGIN internet.test.
\$TTL 60
@ IN SOA ns.a.test. hostmaster.a.test. 1 3600 600 86400 60
@ IN NS ns.a.test.
@ IN MX 10 mx.internet.test.
mx IN A 1.1.1.1
EOF
	# Every other name is NXDOMAIN: no lookup leaves the lab.
	cat >"$d/Corefile" <<EOF
a.test {
	file /dns/a.test.zone
}
b.test {
	file /dns/b.test.zone
}
internet.test {
	file /dns/internet.test.zone
}
$rev {
	file /dns/reverse.zone
}
. {
	template ANY ANY {
		rcode NXDOMAIN
	}
}
EOF
}

write_edge_conf() {
	local s port
	{
		echo 'worker_processes 1;'
		echo 'events {}'
		echo 'stream {'
		for s in a b; do
			for port in "${!OFFSET[@]}"; do
				echo "	server { listen $((BASE[$s] + OFFSET[$port])); proxy_pass ${IP[$s]}:$port; }"
			done
		done
		echo "	server { listen $DNS_PORT; proxy_pass $IP_DNS:53; }"
		echo "	server { listen $DNS_PORT udp; proxy_pass $IP_DNS:53; }"
		echo '}'
	} >"$LAB_STATE/edge.conf"
}

block_rule() {
	iptables "$1" DOCKER-USER -s "$SUBNET.0/24" ! -d "$SUBNET.0/24" -j DROP \
		-m comment --comment "$P: no traffic out of the lab"
}

start_server() {
	local s="$1"
	mkdir -p "$LAB_STATE/$s/etc" "$LAB_STATE/$s/data"
	if [ "$ENGINE" = podman ]; then
		podman unshare chown -R 2000:2000 "$LAB_STATE/$s"
	else
		chown -R 2000:2000 "$LAB_STATE/$s"
	fi
	docker run -d --name "$P-$s" --hostname "mail.$s.test" \
		--network "$NET" --ip "${IP[$s]}" --dns "$IP_DNS" \
		--env-file "$LAB_STATE/$s.env" \
		-v "$LAB_STATE/$s/etc:/etc/stalwart" -v "$LAB_STATE/$s/data:/var/lib/stalwart" \
		"$STALWART_IMAGE" >/dev/null
}

cmd_up() {
	need_root
	mkdir -p "$LAB_STATE"
	chmod 700 "$LAB_STATE"
	local s fresh=""
	[ -e "$LAB_STATE/a/etc/config.json" ] || fresh=1
	write_zones
	write_edge_conf
	docker network inspect "$NET" >/dev/null 2>&1 ||
		docker network create --internal ${DNS_OFF:+"$DNS_OFF"} --subnet "$SUBNET.0/24" "$NET" >/dev/null
	docker network inspect "$EDGE_NET" >/dev/null 2>&1 ||
		docker network create "$EDGE_NET" >/dev/null
	# Rootless podman adds no rule: its internal network has no route out.
	[ "$ENGINE" = podman ] || block_rule -C 2>/dev/null || block_rule -I
	if ! running "$P-dns"; then
		docker rm -f "$P-dns" >/dev/null 2>&1 || true
		docker run -d --name "$P-dns" --network "$NET" --ip "$IP_DNS" \
			-v "$LAB_STATE/dns:/dns:ro" "$DNS_IMAGE" -conf /dns/Corefile >/dev/null
	fi
	if ! running "$P-edge"; then
		docker rm -f "$P-edge" >/dev/null 2>&1 || true
		local publish=() port
		for s in a b; do
			for port in "${!OFFSET[@]}"; do
				port=$((BASE[$s] + OFFSET[$port]))
				publish+=(-p "${LAB_BIND:+$LAB_BIND:}$port:$port")
			done
		done
		publish+=(-p "${LAB_BIND:+$LAB_BIND:}$DNS_PORT:$DNS_PORT" -p "${LAB_BIND:+$LAB_BIND:}$DNS_PORT:$DNS_PORT/udp")
		docker create --name "$P-edge" --network "$EDGE_NET" "${publish[@]}" \
			-v "$LAB_STATE/edge.conf:/etc/nginx/nginx.conf:ro" "$EDGE_IMAGE" >/dev/null
		docker network connect --ip "$IP_EDGE" "$NET" "$P-edge"
		docker start "$P-edge" >/dev/null
	fi
	for s in a b; do
		lab_py password "admin-$s"
		(umask 077 && printf 'STALWART_RECOVERY_ADMIN=admin:%s\n' \
			"$(sed -n "s/^admin-$s=//p" "$LAB_STATE/passwords")" >"$LAB_STATE/$s.env")
		running "$P-$s" && continue
		docker rm -f "$P-$s" >/dev/null 2>&1 || true
		start_server "$s"
	done
	if [ -n "$fresh" ]; then
		for s in a b; do
			lab_py wait "$s"
			lab_py bootstrap "$s" "$s.test"
			docker restart "$P-$s" >/dev/null
			lab_py wait "$s"
			# shellcheck disable=SC2086 # USERS holds a word list
			lab_py provision "$s" "$s.test" ${USERS[$s]}
			docker restart "$P-$s" >/dev/null
		done
	fi
	for s in a b; do
		lab_py wait "$s"
		if [ "$(lab_py plain-clients "$s")" = changed ]; then
			docker restart "$P-$s" >/dev/null
			lab_py wait "$s"
		fi
	done
	log "up: Stalwart $(docker exec "$P-a" stalwart --version 2>/dev/null || echo "($STALWART_IMAGE)")"
	cmd_status
}

cmd_down() {
	need_root
	local c
	for c in edge a b dns; do docker rm -f "$P-$c" >/dev/null 2>&1 || true; done
	docker network rm "$NET" "$EDGE_NET" >/dev/null 2>&1 || true
	[ "$ENGINE" = podman ] || while block_rule -C 2>/dev/null; do block_rule -D; done
	log "down"
}

cmd_reset() {
	cmd_down
	case "$LAB_STATE" in
	/ | "") die "refusing to delete '$LAB_STATE'" ;;
	esac
	rm -rf "$LAB_STATE"
	cmd_up
}

cmd_status() {
	docker ps -a --filter "name=^$P-" --format '{{.Names}} {{.Status}}'
	local s
	for s in a b; do
		log "mail.$s.test: JMAP/HTTP $((BASE[$s] + 80)) HTTPS $((BASE[$s] + 43))" \
			"submission $((BASE[$s] + 87)) submissions $((BASE[$s] + 65))" \
			"IMAP $((BASE[$s] + 14)) IMAPS $((BASE[$s] + 93)) autoconfig $((BASE[$s] + 8))" \
			"accounts: ${USERS[$s]}"
	done
	log "DNS stub: port $DNS_PORT (TCP and UDP)"
}

# Run a command in a throwaway container on the lab network.
probe() { docker run --rm --network "$NET" --dns "$IP_DNS" "$PROBE_IMAGE" "$@"; }

cmd_test() {
	need_root
	local fail=0 s host port out
	log "test: DNS stub"
	for q in "MX a.test" "MX b.test" "SRV _jmap._tcp.b.test" "SRV _submission._tcp.a.test" \
		"A autoconfig.b.test"; do
		# shellcheck disable=SC2086 # q is "TYPE NAME"
		out="$(probe nslookup -type=${q% *} ${q#* } "$IP_DNS" 2>&1 | grep -E 'mail exchanger|service|Address: 172' || true)"
		if [ -n "$out" ]; then log "PASS: $q: $(echo "$out" | head -1 | tr -s ' \t' ' ')"; else
			log "FAIL: $q"; fail=1
		fi
	done
	out="$(probe wget -q -O - "http://autoconfig.a.test/mail/config-v1.1.xml?emailaddress=alice@a.test" 2>&1 || true)"
	if echo "$out" | grep -q '<hostname>mail.a.test</hostname>'; then log "PASS: autoconfig for alice@a.test"; else
		log "FAIL: autoconfig: $(echo "$out" | head -3)"; fail=1
	fi

	log "test: SMTP between the servers"
	lab_py smoke || fail=1

	log "test: nothing leaves the lab"
	# Control: the same probe reaches the internet from a normal network.
	if docker run --rm "$PROBE_IMAGE" nc -z -w 5 1.1.1.1 443 2>/dev/null; then
		log "control: 1.1.1.1:443 is reachable from the default Docker network"
	else
		log "control: the host itself has no route to 1.1.1.1:443; the checks below prove less"
	fi
	local leaks=0
	for host in 1.1.1.1 8.8.8.8; do
		for port in 25 465 587 2525 443; do
			for s in a b; do
				if docker exec "$P-$s" timeout 5 bash -c "echo >/dev/tcp/$host/$port" 2>/dev/null; then
					log "FAIL: mail.$s.test connects to $host:$port"; leaks=1
				fi
			done
			if probe nc -z -w 5 "$host" "$port" 2>/dev/null; then
				log "FAIL: the lab network connects to $host:$port"; leaks=1
			fi
		done
	done
	if [ "$leaks" = 0 ]; then
		log "PASS: no TCP connection to 1.1.1.1 or 8.8.8.8 (ports 25 465 587 2525 443) from mail.a.test, mail.b.test or the lab network"
	else
		fail=1
	fi
	for s in a b; do
		if out="$(docker exec "$P-$s" getent hosts gmail.com 2>&1)"; then
			log "FAIL: mail.$s.test resolves gmail.com: $out"; fail=1
		else
			log "PASS: mail.$s.test cannot resolve gmail.com"
		fi
	done
	# Neither server relays for a client that has not signed in.
	for s in a b; do
		# shellcheck disable=SC2016 # expanded by the probe shell
		out="$(probe sh -c 'for l in "EHLO probe.test" "MAIL FROM:<x@probe.test>" \
			"RCPT TO:<outside@example.com>" QUIT; do sleep 1; printf "%s\r\n" "$l"; done |
			nc -w 5 "$0" 25' "${IP[$s]}" 2>&1 | tr -d '\r' || true)"
		if echo "$out" | grep -qE '^5[0-9][0-9]'; then
			log "PASS: mail.$s.test refuses to relay: $(echo "$out" | grep -E '^5[0-9][0-9]' | head -1)"
		else
			log "FAIL: mail.$s.test relay answer: $(echo "$out" | tail -3 | tr '\n' ' ')"; fail=1
		fi
	done
	lab_py routes || fail=1
	lab_py outbound || fail=1
	if [ "$fail" = 0 ]; then log "test: PASS"; else log "test: FAIL"; fi
	return "$fail"
}

cmd_matrix() {
	need_root
	local s
	for s in a b; do running "$P-$s" || die "the lab is not up"; done
	local -A max=([a]=104857600 [b]="$LAB_B_MAX_SIZE")
	for s in a b; do
		if [ "$(lab_py matrix-config "$s" "${max[$s]}")" = changed ]; then
			docker restart "$P-$s" >/dev/null
			lab_py wait "$s"
		fi
	done
	log "$1: Stalwart $(docker exec "$P-a" stalwart --version 2>/dev/null || echo "($STALWART_IMAGE)")"
	local script=matrix.py
	case "$1" in
	sharing-matrix) script=sharing.py ;;
	mixed-matrix) script=mixed.py ;;
	esac
	python3 "$ROOT/ci/two-server-lab/$script" "$@"
}

case "${1:-}" in
up) cmd_up ;;
down) cmd_down ;;
reset) cmd_reset ;;
test) cmd_test ;;
status) cmd_status ;;
mail-matrix | invite-matrix | sharing-matrix | mixed-matrix) cmd_matrix "$@" ;;
*) die "usage: $0 up|down|reset|test|status|mail-matrix|invite-matrix|sharing-matrix|mixed-matrix" ;;
esac
