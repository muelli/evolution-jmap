# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: new mail shows in the open folder with no manual refresh.

Another client adds each message with a plain JMAP `Email/set` call, as a
delivery does. The account uses its own `live_proxy.py` in front of the
server, so the scenario can drop the network. The mock serves WebSocket and
closes a WebSocket that sends nothing for `IDLE_LIMIT` seconds, as a real
server does. The steps:

1. Evolution opens the Inbox and stays idle for longer than the idle limit.
   The keep-alive pings must hold the WebSocket: no new connection.
   A new message must show within `ARRIVAL_SECONDS`.
2. The relay drops all traffic of Evolution for `DROP_SECONDS`, with no
   close, longer than the ping interval and the ping timeout. A message
   arrives during the drop. When the drop ends, it must show, and a second
   message after the drop must show too.
3. SIGSTOP freezes every Evolution process for `FREEZE_SECONDS`, longer than
   the idle limit, as a stand-in for a suspend and resume. The server closes
   the idle WebSocket. A message arrives during the freeze. After SIGCONT, it
   must show, and a second message after the freeze must show too.

After each fault, the log must show a new WebSocket connection. At the end,
each fallback to HTTP in the log has a return to WebSocket after it, the log
has no WARN or ERROR of our crates before the faults, and no ERROR after them.

With `--live`, the account is the live user's. Set `GUI_SCENARIO_FREEZE_SECONDS`
to longer than the WebSocket idle limit of the server, for example 900, and
`GUI_SCENARIO_IDLE_SECONDS` to longer than that limit too. With
`GUI_SCENARIO_SMTP_URL` (`smtps://host:port`), `GUI_SCENARIO_SMTP_USER` and
`GUI_SCENARIO_SMTP_PASSWORD`, each message comes over SMTP from that user, not
from `Email/set`. A live subject has a tag of the run, so old mail does not
match.
"""

import os
import re
import signal
import smtplib
import ssl
import subprocess
import sys
import time
import urllib.parse
from email.message import EmailMessage

from scenario import (
    ARTIFACTS,
    EVOLUTION_PROCESS,
    JMAP_URL,
    LIVE_PASSWORD,
    LIVE_USER,
    MOCK_PORT,
    Jmap,
    ScenarioFailure,
    authenticate,
    evolution_log,
    find,
    main,
    message_list,
    say,
    screenshot,
    select_folder,
    wait_for,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
# Longer than the 30 s ping interval of the client, as on a real server.
IDLE_LIMIT = 45
ARRIVAL_SECONDS = 60
DROP_SECONDS = int(os.environ.get("GUI_SCENARIO_DROP_SECONDS") or "50")
FREEZE_SECONDS = int(os.environ.get("GUI_SCENARIO_FREEZE_SECONDS") or str(IDLE_LIMIT + 25))
IDLE_SECONDS = int(os.environ.get("GUI_SCENARIO_IDLE_SECONDS") or str(IDLE_LIMIT + 15))
SMTP_URL = os.environ.get("GUI_SCENARIO_SMTP_URL", "") if LIVE_USER else ""
TAG = f" {int(time.time())}" if LIVE_USER else ""
PROXY_PORT = int(MOCK_PORT) + 1
PID_FILE = os.path.join(ARTIFACTS, "new-mail-proxy.pid")
DROP_FILE = os.path.join(ARTIFACTS, "new-mail-drop")
PROCESSES = (EVOLUTION_PROCESS, "evolution-source-registry", "evolution-addressbook-factory",
             "evolution-calendar-factory")
CONNECTED = r"WebSocket API transport connected"
FALLBACK = r"WebSocket upgrade failed; falling back to HTTP"
RETURN = r"WebSocket works again; requests leave HTTP"
PROBLEM = re.compile(r"^(\S+) +(WARN|ERROR) (jmap_\S*|evolution_jmap\S*)(.*)$", re.MULTILINE)


def config_args():
    return ["--websocket-idle-limit", str(IDLE_LIMIT),
            "--advertise-origin", f"http://127.0.0.1:{PROXY_PORT}"]


def server():
    if LIVE_USER:
        return Jmap(url=f"http://127.0.0.1:{PROXY_PORT}", user=LIVE_USER,
                    password=LIVE_PASSWORD, rebase=True)
    return Jmap(url=f"http://127.0.0.1:{PROXY_PORT}")


def setup():
    parsed = urllib.parse.urlsplit(JMAP_URL)
    with open(os.path.join(ARTIFACTS, "new-mail-proxy.log"), "a", encoding="utf-8") as log:
        proxy = subprocess.Popen(
            [sys.executable, "-m", "live_proxy", str(PROXY_PORT), parsed.hostname,
             str(parsed.port), "", DROP_FILE],
            stdout=log, stderr=log,
        )
    with open(PID_FILE, "w", encoding="utf-8") as pid_file:
        pid_file.write(str(proxy.pid))
    write_standalone_mail_account(ACCOUNT, port=PROXY_PORT, user=LIVE_USER or None)
    say(f"setup: account sources written, routed through the relay on port {PROXY_PORT}")


def stop_proxy():
    try:
        with open(PID_FILE, encoding="utf-8") as pid_file:
            os.kill(int(pid_file.read().strip()), signal.SIGTERM)
    except (OSError, ValueError):
        pass


def deliver(jmap, inbox, subject):
    """Add a new unread message to the Inbox, as a delivery does."""
    subject += TAG
    if SMTP_URL:
        return deliver_smtp(subject)
    created = jmap.call("Email/set", {"create": {"n": {
        "mailboxIds": {inbox: True},
        "from": [{"name": "Sender", "email": "sender@example.test"}],
        "to": [{"name": "Alice", "email": "alice@example.com"}],
        "subject": subject,
        "keywords": {},
        "bodyValues": {"b": {"value": f"{subject}."}},
        "textBody": [{"partId": "b", "type": "text/plain"}],
    }}})
    if "n" not in (created.get("created") or {}):
        raise ScenarioFailure(f"the server did not create {subject!r}: {created}")
    say(f"server: delivered {subject!r}")
    return time.monotonic()


def deliver_smtp(subject):
    """Submit a message to the live user over SMTP with implicit TLS."""
    parsed = urllib.parse.urlsplit(SMTP_URL)
    if parsed.scheme != "smtps":
        raise ScenarioFailure(f"GUI_SCENARIO_SMTP_URL must be smtps://, not {parsed.scheme}://")
    sender = os.environ["GUI_SCENARIO_SMTP_USER"]
    message = EmailMessage()
    message["From"], message["To"], message["Subject"] = sender, LIVE_USER, subject
    message.set_content(f"{subject}.")
    # A test server with a self-signed certificate.
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    with smtplib.SMTP_SSL(parsed.hostname, parsed.port or 465, timeout=30,
                          context=context) as smtp:
        smtp.login(sender, os.environ["GUI_SCENARIO_SMTP_PASSWORD"])
        smtp.send_message(message)
    say(f"smtp: {sender} sent {subject!r}")
    return time.monotonic()


def expect_shown(subject, since):
    subject += TAG
    wait_for(lambda: find(message_list(), "table cell", subject),
             f"message {subject!r} in the message list", timeout=ARRIVAL_SECONDS)
    say(f"the message list shows {subject!r} after {time.monotonic() - since:.1f} s")


def connections():
    return len(re.findall(CONNECTED, evolution_log()))


def expect_new_connection(before, what):
    wait_for(lambda: connections() > before, f"a new WebSocket connection after {what}",
             timeout=ARRIVAL_SECONDS)
    say(f"log: a new WebSocket connection after {what} ({connections()} in all)")


def session_pids():
    """Return the pids of the processes of this session that PROCESSES names.

    The kernel cuts a `comm` name to 15 characters, so compare the start only.
    """
    marker = f"XDG_CACHE_HOME={os.environ['XDG_CACHE_HOME']}".encode()
    pids = []
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            with open(f"/proc/{entry}/comm", encoding="utf-8") as comm:
                name = comm.read().strip()
            if not name or not any(process.startswith(name) for process in PROCESSES):
                continue
            with open(f"/proc/{entry}/environ", "rb") as environ:
                if marker in environ.read().split(b"\0"):
                    pids.append(int(entry))
        except OSError:
            pass
    return pids


def problems(log):
    """Return the WARN and ERROR lines of our crates in `log`."""
    return [match.group(0) for match in PROBLEM.finditer(log)]


def run():
    try:
        if LIVE_USER:
            authenticate(LIVE_PASSWORD, remember=True)
        steps(server())
    finally:
        stop_proxy()


def steps(jmap):
    inbox = jmap.mailbox_id("inbox")
    select_folder(ACCOUNT, "Inbox")
    wait_for(lambda: connections() > 0, "a WebSocket connection in the log")
    first = connections()
    say(f"log: WebSocket in use ({first} connection)")

    say(f"idle: no action for {IDLE_SECONDS} s")
    time.sleep(IDLE_SECONDS)
    expect_shown("New mail while idle", deliver(jmap, inbox, "New mail while idle"))
    if connections() != first:
        raise ScenarioFailure(
            f"the idle WebSocket did not stay open: {connections() - first} new connection(s)")
    screenshot("idle")
    quiet = len(problems(evolution_log()))

    before = connections()
    open(DROP_FILE, "w", encoding="utf-8").close()
    say(f"drop: the relay drops all traffic for {DROP_SECONDS} s")
    try:
        time.sleep(5)
        deliver(jmap, inbox, "New mail during the drop")
        time.sleep(DROP_SECONDS - 5)
    finally:
        os.remove(DROP_FILE)
    ended = time.monotonic()
    say("drop: ended")
    expect_shown("New mail during the drop", ended)
    expect_new_connection(before, "the drop")
    expect_shown("New mail after the drop", deliver(jmap, inbox, "New mail after the drop"))
    screenshot("drop")

    before = connections()
    pids = session_pids()
    for pid in pids:
        os.kill(pid, signal.SIGSTOP)
    say(f"freeze: SIGSTOP to {len(pids)} processes for {FREEZE_SECONDS} s")
    try:
        time.sleep(5)
        deliver(jmap, inbox, "New mail during the freeze")
        time.sleep(FREEZE_SECONDS - 5)
    finally:
        for pid in pids:
            try:
                os.kill(pid, signal.SIGCONT)
            except ProcessLookupError:
                pass
    ended = time.monotonic()
    say("freeze: SIGCONT")
    expect_shown("New mail during the freeze", ended)
    expect_new_connection(before, "the freeze")
    expect_shown("New mail after the freeze", deliver(jmap, inbox, "New mail after the freeze"))
    screenshot("freeze")

    log = evolution_log()
    fallbacks, returns = len(re.findall(FALLBACK, log)), len(re.findall(RETURN, log))
    say(f"log: {fallbacks} fallback(s) to HTTP, {returns} return(s) to WebSocket")
    if fallbacks != returns:
        raise ScenarioFailure("the log shows a fallback to HTTP with no return to WebSocket")
    lines = problems(log)
    say(f"log: {quiet} WARN or ERROR line(s) before the faults, {len(lines) - quiet} after")
    for line in lines:
        say(f"log: {line}")
    if quiet:
        raise ScenarioFailure("the log shows WARN or ERROR lines with no fault")
    unexpected = [line for line in lines[quiet:] if " ERROR " in line]
    if unexpected:
        raise ScenarioFailure("the log shows errors after the faults:\n" + "\n".join(unexpected[:5]))


if __name__ == "__main__":
    main(setup, run, mock_args=config_args())
