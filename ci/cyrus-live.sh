#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Run GUI scenarios against a local Cyrus server (ci/cyrus-oracle.sh).
#
# Usage: ci/cyrus-live.sh [SCENARIO...]
#
# With no scenario, the script runs the first-run scenarios that do not need
# OAuth 2.0, the calendar colour scenario and the offline folder option
# scenario. Cyrus has no OAuth 2.0 server, so account-wizard-password-choice
# cannot find its second result there. Before each scenario, it creates the account again, with one
# message in the Inbox. Cyrus uses ports of its own (18080 and up), so a
# dovecot oracle or a second Cyrus on the default ports does not stop it.
# CYRUS_LIVE_KEEP=1 keeps the Cyrus container after the run.
#
# The scenario name "soak" runs ci/soak.sh against Cyrus. Set SOAK_LOAD_PY as
# for ci/soak.sh. CYRUS_LIVE_SOAK_DURATION (default 30m) and
# CYRUS_LIVE_SOAK_INTERVAL (default 5m) set the length and the sample interval.
# The exit status is 1 if a scenario fails.

set -u

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export CYRUS_ORACLE_NAME="${CYRUS_ORACLE_NAME:-evolution-jmap-cyrus-live}"
export CYRUS_ORACLE_HTTP_PORT="${CYRUS_ORACLE_HTTP_PORT:-18080}"
export CYRUS_ORACLE_WEB_PORT="${CYRUS_ORACLE_WEB_PORT:-18001}"
export CYRUS_ORACLE_IMAP_PORT="${CYRUS_ORACLE_IMAP_PORT:-18143}"
export CYRUS_ORACLE_POP3_PORT="${CYRUS_ORACLE_POP3_PORT:-18110}"
export CYRUS_ORACLE_LMTP_PORT="${CYRUS_ORACLE_LMTP_PORT:-18024}"
export CYRUS_ORACLE_SIEVE_PORT="${CYRUS_ORACLE_SIEVE_PORT:-14190}"
export CYRUS_ORACLE_SMTP_PORT="${CYRUS_ORACLE_SMTP_PORT:-18587}"
export CYRUS_ORACLE_MAILPIT_PORT="${CYRUS_ORACLE_MAILPIT_PORT:-18025}"

USER_ID="${CYRUS_LIVE_USER:-cyruslive}"
DOMAIN="${CYRUS_ORACLE_DOMAIN:-example.com}"
PASSWORD="${CYRUS_ORACLE_PASSWORD:-password}"
URL="http://127.0.0.1:${CYRUS_ORACLE_HTTP_PORT}"

DEFAULT_SCENARIOS=(
	first-run-mail-account
	first-run-collection-account
	first-run-accounts-add
	account-wizard-imap-smtp-lookup-too
	calendar-colour
	offline-sync-folder-option
)

if [ "$#" -gt 0 ]; then
	scenarios=("$@")
else
	scenarios=("${DEFAULT_SCENARIOS[@]}")
fi

started=0
if ! podman container exists "$CYRUS_ORACLE_NAME" ||
	[ "$(podman inspect -f '{{.State.Running}}' "$CYRUS_ORACLE_NAME" 2>/dev/null)" != "true" ]; then
	"$ROOT/ci/cyrus-oracle.sh" start || exit 2
	started=1
fi
if [ "$started" -eq 1 ] && [ "${CYRUS_LIVE_KEEP:-0}" != "1" ]; then
	trap '"$ROOT/ci/cyrus-oracle.sh" stop >/dev/null' EXIT
fi

# Create the account again, with one message in the Inbox.
reset_account() {
	"$ROOT/ci/cyrus-oracle.sh" delete-user "$USER_ID" >/dev/null 2>&1
	"$ROOT/ci/cyrus-oracle.sh" seed "$USER_ID" || return 1
	python3 - "$URL" "$USER_ID@$DOMAIN" "$PASSWORD" <<'EOF'
import base64, json, sys, urllib.request

url, user, password = sys.argv[1:]
auth = "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()


def call(calls):
    body = {"using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"], "methodCalls": calls}
    request = urllib.request.Request(
        url + "/jmap/",
        data=json.dumps(body).encode(),
        headers={"Authorization": auth, "Content-Type": "application/json"},
    )
    return json.load(urllib.request.urlopen(request, timeout=30))["methodResponses"]


# This server needs the accountId in each call: read it from the session.
session = urllib.request.Request(url + "/.well-known/jmap", headers={"Authorization": auth})
account_id = json.load(urllib.request.urlopen(session, timeout=30))["primaryAccounts"]["urn:ietf:params:jmap:mail"]
mailboxes = call([["Mailbox/get", {"accountId": account_id, "properties": ["role"]}, "0"]])[0][1]
inbox = next(m["id"] for m in mailboxes["list"] if m.get("role") == "inbox")
email = {
    "mailboxIds": {inbox: True},
    "from": [{"name": "Cyrus Live", "email": "sender@example.com"}],
    "to": [{"email": user}],
    "subject": "Welcome to the Cyrus run",
    "bodyValues": {"1": {"value": "One message for the first run.\n"}},
    "textBody": [{"partId": "1", "type": "text/plain"}],
}
answer = call([["Email/set", {"accountId": account_id, "create": {"m": email}}, "0"]])[0][1]
if "m" not in (answer.get("created") or {}):
    sys.exit(f"cyrus-live: Email/set did not create the message: {answer}")
EOF
}

export GUI_SCENARIO_JMAP_URL="$URL"
export GUI_SCENARIO_USER="$USER_ID@$DOMAIN"
export GUI_SCENARIO_PASSWORD="$PASSWORD"

failed=()
for scenario in "${scenarios[@]}"; do
	reset_account || exit 2
	echo "cyrus-live: $scenario"
	if [ "$scenario" = soak ]; then
		run=("$ROOT/ci/soak.sh" --duration "${CYRUS_LIVE_SOAK_DURATION:-30m}"
			--interval "${CYRUS_LIVE_SOAK_INTERVAL:-5m}")
	else
		run=("$ROOT/ci/gui-scenario/run.sh" --live "$scenario")
	fi
	if ! "${run[@]}"; then
		failed+=("$scenario")
	fi
done

if [ "${#failed[@]}" -gt 0 ]; then
	echo "cyrus-live: failed: ${failed[*]}" >&2
	exit 1
fi
echo "cyrus-live: all ${#scenarios[@]} scenarios pass"
