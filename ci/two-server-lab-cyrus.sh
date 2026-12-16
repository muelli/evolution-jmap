#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The two-server lab with Cyrus IMAP as server B, in rootless podman.
#
# Usage: ci/two-server-lab-cyrus.sh up|down|reset|test|status|mail-matrix|invite-matrix
#
#   up      start the lab; the first start creates server A and its accounts
#   down    remove the containers and networks; keep the state of server A
#   reset   down, delete the state, then up
#   test    alice@a.test to bob@b.test and back over SMTP
#   status  list the containers and the client ports
#   mail-matrix [case...]  the mail cases of ci/two-server-lab.sh
#   invite-matrix          the invite cases of ci/two-server-lab.sh; needs LAB_CAL_AGENT
#
# Server A is Stalwart (mail.a.test: alice, dave). Server B is the Cyrus
# test image of ci/cyrus-oracle.sh (mail.b.test: bob, carol); its Postfix
# takes mail for b.test and sends all other mail to server A. A DNS stub
# answers for a.test and b.test only. The three sit on an internal network
# with no route out; an nginx container publishes the client ports on
# 127.0.0.1. Server B keeps no state: each start creates it again.
#
# Needs podman (no root), python3, curl and dpkg-deb.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LAB_PY="$ROOT/ci/two-server-lab/lab.py"

P="${LAB_PREFIX:-twolab-cyrus}"
STALWART_IMAGE="${LAB_STALWART_IMAGE:-docker.io/stalwartlabs/stalwart:v1.2.3}"
# The image and digest of ci/cyrus-oracle.sh: Cyrus JMAP 3.13.8.
CYRUS_IMAGE="${LAB_CYRUS_IMAGE:-ghcr.io/cyrusimap/cyrus-docker-test-server@sha256:035aa4ffdb84df95a1057645d05c9a156dde74e5787ef1a11f7d9c244a38b2c0}"
DNS_IMAGE="${LAB_DNS_IMAGE:-docker.io/coredns/coredns:1.12.1}"
EDGE_IMAGE="${LAB_EDGE_IMAGE:-docker.io/library/nginx:1.27.5-alpine}"
export LAB_STATE="${LAB_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/two-server-lab-cyrus}"
export LAB_CLIENT_HOST=127.0.0.1
export LAB_B_KIND=cyrus
SUBNET="${LAB_SUBNET:-172.30.54}"
IP_DNS="$SUBNET.53"
IP_EDGE="$SUBNET.2"
declare -A IP=([a]="$SUBNET.10" [b]="$SUBNET.20")
A_BASE="${LAB_A_PORT_BASE:-18400}"
B_BASE="${LAB_B_PORT_BASE:-18500}"
export LAB_A_HTTP=$((A_BASE + 80)) LAB_B_HTTP=$((B_BASE + 80))
B_ADMIN=$((B_BASE + 1))
B_IMAP=$((B_BASE + 14))
# SMTP of server B for a client such as Evolution with IMAP and SMTP (no authentication).
B_SMTP=$((B_BASE + 25))
# The SMTP size limit of server B, as on the Stalwart lab.
export LAB_B_MAX_SIZE="${LAB_B_MAX_SIZE:-41943040}"
# notifyd of the Cyrus image needs libzephyr.so.4, which the image does not hold.
ZEPHYR_DEB_URL="${LAB_ZEPHYR_DEB_URL:-http://deb.debian.org/debian/pool/main/z/zephyr/libzephyr4_3.1.2-1.1+b1_amd64.deb}"
ZEPHYR_DEB_SHA256=167b80cd11c113704427c3ef8a4d0efdbbb273c88d9c97e9154ff0ad7896f3c1
USERS_A="alice dave"
USERS_B="bob carol"
NET="$P-net"
EDGE_NET="$P-edge"

log() { printf 'two-server-lab-cyrus: %s\n' "$*"; }
die() { log "$*" >&2; exit 1; }
lab_py() { python3 "$LAB_PY" "$@"; }
running() { [ "$(podman inspect -f '{{.State.Running}}' "$1" 2>/dev/null)" = true ]; }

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
	cat >"$d/Corefile" <<EOF
a.test {
	file /dns/a.test.zone
}
b.test {
	file /dns/b.test.zone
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
	cat >"$LAB_STATE/edge.conf" <<EOF
worker_processes 1;
events {}
stream {
	server { listen $LAB_A_HTTP; proxy_pass ${IP[a]}:8080; }
	server { listen $LAB_B_HTTP; proxy_pass ${IP[b]}:8080; }
	server { listen $B_ADMIN; proxy_pass ${IP[b]}:8001; }
	server { listen $B_IMAP; proxy_pass ${IP[b]}:8143; }
	server { listen $B_SMTP; proxy_pass ${IP[b]}:25; }
}
EOF
}

start_a() {
	podman run -d --name "$P-a" --hostname mail.a.test \
		--network "$NET" --ip "${IP[a]}" --dns "$IP_DNS" \
		--env-file "$LAB_STATE/a.env" \
		-v "$P-a-etc:/etc/stalwart" -v "$P-a-data:/var/lib/stalwart" \
		"$STALWART_IMAGE" >/dev/null
}

start_b() {
	# Postfix of server B sends everything that is not for b.test to server A.
	# b.test is not the default domain of Cyrus: Cyrus 3.13 gives a user of the
	# default domain an identity with an empty email, and refuses Identity/set.
	podman run -d --name "$P-b" --hostname mail.b.test \
		--network "$NET" --ip "${IP[b]}" --dns "$IP_DNS" \
		-e SERVERNAME=mail -e DEFAULTDOMAIN=default.invalid \
		-e "JMAPBASEURL=http://$LAB_CLIENT_HOST:$LAB_B_HTTP" \
		-e "RELAYHOST=[${IP[a]}]:25" \
		"$CYRUS_IMAGE" >/dev/null
}

wait_b() {
	local i
	for i in $(seq 1 120); do
		curl -sf -o /dev/null "$@" && return 0
		sleep 1
	done
	die "server B did not answer $* in 120 s"
}

# The folders of ci/cyrus-oracle.sh and a quota of 1 GB for the attachment cases.
B_FOLDERS='{"mailboxes": [{"name": "INBOX", "subscribed": true},
 {"name": "Archive", "subscribed": true, "specialUse": "\\Archive"},
 {"name": "Drafts", "subscribed": true, "specialUse": "\\Drafts"},
 {"name": "Sent", "subscribed": true, "specialUse": "\\Sent"},
 {"name": "Spam", "subscribed": true, "specialUse": "\\Junk"},
 {"name": "Trash", "subscribed": true, "specialUse": "\\Trash"}], "quota_kb": 1048576}'

provision_b() {
	local u
	# Postfix relays for the edge, which forwards the SMTP port of the clients.
	podman exec "$P-b" postconf -e myhostname=mail.b.test mydestination= virtual_mailbox_domains=b.test \
		"message_size_limit=$LAB_B_MAX_SIZE" mailbox_size_limit=0 "mynetworks=127.0.0.0/8 $IP_EDGE/32"
	for u in $USERS_B; do
		# The web admin of the image creates the user with the folders of ci/cyrus-oracle.sh.
		curl -sf -X PUT "http://$LAB_CLIENT_HOST:$B_ADMIN/$u@b.test" \
			-H "Content-Type: application/json" -d "$B_FOLDERS" >/dev/null ||
			die "server B: cannot create $u@b.test"
		lab_py password "$u@b.test"
		log "account $u@b.test on server b"
	done
	# shellcheck disable=SC2046 # one word per account
	lab_py cyrus-acl "$B_IMAP" $(printf '%s@b.test ' $USERS_B)
	# shellcheck disable=SC2046 # one word per account
	lab_py cyrus-imip-sieve $(printf '%s@b.test ' $USERS_B)
	# Postfix refuses an unknown recipient at RCPT, as a real MX does, not with a later bounce.
	# shellcheck disable=SC2086 # USERS_B holds a word list
	printf '%s@b.test OK\n' $USERS_B | podman exec -i "$P-b" sh -c \
		'cat >/etc/postfix/vmailbox && postmap /etc/postfix/vmailbox'
	podman exec "$P-b" postconf -e virtual_mailbox_maps=hash:/etc/postfix/vmailbox
	podman exec "$P-b" postfix reload >/dev/null 2>&1
	enable_imip_b
}

# The image sends no iMIP: its notifyd does not start, and stock Cyrus has no
# notifyd method that mails an iMIP message. Start notifyd and give the
# messages to a program that mails them through Postfix.
enable_imip_b() {
	local deb="$LAB_STATE/libzephyr4.deb" dir
	if [ ! -s "$deb" ]; then
		curl -sfL -o "$deb.part" "$ZEPHYR_DEB_URL" || die "cannot download $ZEPHYR_DEB_URL"
		mv "$deb.part" "$deb"
	fi
	echo "$ZEPHYR_DEB_SHA256  $deb" | sha256sum -c --quiet - || die "$deb: wrong checksum"
	dir="$(mktemp -d)"
	dpkg-deb -x "$deb" "$dir"
	podman cp "$dir/usr/lib/x86_64-linux-gnu/libzephyr.so.4.0.0" "$P-b:/usr/lib/x86_64-linux-gnu/libzephyr.so.4"
	rm -rf "$dir"
	podman cp "$ROOT/ci/two-server-lab/cyrus-imip-mailer.pl" "$P-b:/usr/local/bin/imip-mailer"
	podman exec "$P-b" sh -c '
		chmod 755 /usr/local/bin/imip-mailer
		mkdir -p /var/imap/config/socket && chown cyrus /var/imap/config/socket
		sed -i "s|^imipnotifier:.*|imipnotifier: external|" /etc/imapd.conf
		grep -q "^notify_external:" /etc/imapd.conf ||
			echo "notify_external: /usr/local/bin/imip-mailer" >>/etc/imapd.conf
		grep -q "cmd=\"notifyd\"" /etc/cyrus.conf ||
			sed -i "/^SERVICES {/a\    notify cmd=\"notifyd\" listen=\"/var/imap/config/socket/notify\" proto=\"udp\" prefork=1" /etc/cyrus.conf
		kill -HUP "$(cat /var/run/cyrus/master.pid)"'
}

cmd_up() {
	mkdir -p "$LAB_STATE"
	chmod 700 "$LAB_STATE"
	local fresh=""
	podman volume exists "$P-a-etc" || fresh=1
	write_zones
	write_edge_conf
	podman network exists "$NET" ||
		podman network create --internal --disable-dns --subnet "$SUBNET.0/24" "$NET" >/dev/null
	podman network exists "$EDGE_NET" || podman network create "$EDGE_NET" >/dev/null
	if ! running "$P-dns"; then
		podman rm -f "$P-dns" >/dev/null 2>&1 || true
		podman run -d --name "$P-dns" --network "$NET" --ip "$IP_DNS" \
			-v "$LAB_STATE/dns:/dns:ro,Z" "$DNS_IMAGE" -conf /dns/Corefile >/dev/null
	fi
	if ! running "$P-edge"; then
		podman rm -f "$P-edge" >/dev/null 2>&1 || true
		local port publish=()
		for port in "$LAB_A_HTTP" "$LAB_B_HTTP" "$B_ADMIN" "$B_IMAP" "$B_SMTP"; do
			publish+=(-p "$LAB_CLIENT_HOST:$port:$port")
		done
		podman run -d --name "$P-edge" --network "$EDGE_NET" \
			--network "$NET:ip=$IP_EDGE" "${publish[@]}" \
			-v "$LAB_STATE/edge.conf:/etc/nginx/nginx.conf:ro,Z" "$EDGE_IMAGE" >/dev/null
	fi
	lab_py password admin-a
	(umask 077 && printf 'STALWART_RECOVERY_ADMIN=admin:%s\n' \
		"$(sed -n 's/^admin-a=//p' "$LAB_STATE/passwords")" >"$LAB_STATE/a.env")
	if ! running "$P-a"; then
		podman rm -f "$P-a" >/dev/null 2>&1 || true
		start_a
	fi
	if [ -n "$fresh" ]; then
		lab_py wait a
		lab_py bootstrap a a.test
		podman restart "$P-a" >/dev/null
		lab_py wait a
		# shellcheck disable=SC2086 # USERS_A holds a word list
		lab_py provision a a.test $USERS_A
		podman restart "$P-a" >/dev/null
	fi
	lab_py wait a
	if ! running "$P-b"; then
		podman rm -f "$P-b" >/dev/null 2>&1 || true
		start_b
		wait_b "http://$LAB_CLIENT_HOST:$B_ADMIN/"
		provision_b
		wait_b -u "bob@b.test:x" "http://$LAB_CLIENT_HOST:$LAB_B_HTTP/jmap/"
	fi
	log "up: Stalwart $(podman exec "$P-a" stalwart --version 2>/dev/null || echo "($STALWART_IMAGE)"), Cyrus $(cyrus_version)"
	cmd_status
}

cyrus_version() {
	curl -sf -u "bob@b.test:x" "http://$LAB_CLIENT_HOST:$LAB_B_HTTP/jmap/" | python3 -c \
		'import json,sys; print(json.load(sys.stdin)["capabilities"]["urn:ietf:params:jmap:core:backendInfo"]["product"]["version"])' \
		2>/dev/null || echo "?"
}

cmd_down() {
	local c
	for c in edge a b dns; do podman rm -f "$P-$c" >/dev/null 2>&1 || true; done
	podman network rm "$NET" "$EDGE_NET" >/dev/null 2>&1 || true
	log "down"
}

cmd_reset() {
	cmd_down
	podman volume rm -f "$P-a-etc" "$P-a-data" >/dev/null 2>&1 || true
	case "$LAB_STATE" in
	/ | "" | "$HOME") die "refusing to delete '$LAB_STATE'" ;;
	esac
	rm -rf "$LAB_STATE"
	cmd_up
}

cmd_status() {
	podman ps -a --filter "name=^$P-" --format '{{.Names}} {{.Status}}'
	log "mail.a.test (Stalwart): JMAP http://$LAB_CLIENT_HOST:$LAB_A_HTTP accounts: $USERS_A"
	log "mail.b.test (Cyrus): JMAP http://$LAB_CLIENT_HOST:$LAB_B_HTTP/jmap/ accounts: $USERS_B"
	log "mail.b.test (Cyrus): IMAP imap://$LAB_CLIENT_HOST:$B_IMAP SMTP smtp://$LAB_CLIENT_HOST:$B_SMTP"
	log "passwords: $LAB_STATE/passwords"
}

need_up() {
	local c
	for c in a b dns edge; do running "$P-$c" || die "the lab is not up"; done
}

cmd_test() {
	need_up
	lab_py smoke
}

cmd_matrix() {
	need_up
	if [ "$(lab_py matrix-config a 104857600)" = changed ]; then
		podman restart "$P-a" >/dev/null
		lab_py wait a
	fi
	log "$1: Stalwart $(podman exec "$P-a" stalwart --version 2>/dev/null || echo "($STALWART_IMAGE)"), Cyrus $(cyrus_version)"
	python3 "$ROOT/ci/two-server-lab/matrix.py" "$@"
}

case "${1:-}" in
up) cmd_up ;;
down) cmd_down ;;
reset) cmd_reset ;;
test) cmd_test ;;
status) cmd_status ;;
mail-matrix | invite-matrix) cmd_matrix "$@" ;;
*) die "usage: $0 up|down|reset|test|status|mail-matrix|invite-matrix" ;;
esac
