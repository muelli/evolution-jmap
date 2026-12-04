# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: the wizard keeps JMAP mail when IMAP and SMTP lookups also match.

A server such as Stalwart also serves CalDAV, IMAP and SMTP. Then the other
lookups of Evolution also find the server, and the wizard turns on each
result next to the JMAP result. The wizard writes the Mail Receive and Mail
Send results after the JMAP result, into the same mail account and
transport. Without a guard, the account gets the backends `imapx` and
`smtp` with the JMAP sign-in method, and mail fails with "authentication
failed".

The mock has no CalDAV, IMAP or SMTP. This scenario serves a small CalDAV
stub on STUB_PORT, and a small DNS stub that answers the SRV queries of
Evolution for `_imaps` and `_submission` in the domain of the address. The
DNS stub replaces /etc/resolv.conf for the run, so the scenario runs only in
the container. Nothing listens on the IMAP and SMTP servers. The Server
field names the mock first and the CalDAV stub second.

Evolution's autoconfig results keep a backend name that is already set, but
its SRV results always set `imapx` and `smtp`. Thus only SRV records give
the failure.

The account is JMAP only. Thus the results table shows only the parts that
the wizard makes: while a JMAP result is on, the other Collection results
and the Mail Receive and Mail Send groups are off.

The scenario keeps all lookups on, as a user does. It does these steps in
File > New > Collection Account:

1. Enter the address and both servers, and look up.
2. The JMAP OAuth 2.0 result is on. The Mail Receive and Mail Send groups
   and the CalDAV result are off.
3. Turn on Mail Receive: the JMAP result goes off. Turn on the JMAP result
   again: Mail Receive goes off. On the mock, do the same with the CalDAV
   result.
4. Finish.
5. The collection has `BackendName=jmap` and `Method=JMAP`, and no
   `CalendarUrl` or `ContactsUrl`.
6. The mail account and transport have the backend `jmap` and the method
   of the collection.
7. The Inbox shows in the folder tree. The collection signs in with OAuth
   2.0. No log has a refused sign-in or an error of evolution-jmap.

With run.sh --live, the same steps run against a real server, with these
differences. The address is GUI_SCENARIO_USER, and the SRV records are in
its domain, as for a real host. There is no CalDAV stub. The CalDAV of
the real server answers 401 to the lookup, which has no password yet, so
the results table has no CalDAV result. The issuer of the real server
is its own host name, not the address of live_proxy.py, so the lookup
offers only the password result. The scenario answers the password
question after Finish.
"""

import http.server
import os
import re
import socket
import struct
import threading

import pyatspi

from first_run import answer_question
from scenario import (
    JMAP_URL,
    LIVE_USER,
    SOURCES,
    ScenarioFailure,
    descendants,
    do_action,
    evolution_log,
    expect_log,
    expect_no_errors,
    find,
    folder_cell,
    is_showing,
    main,
    menu_item,
    say,
    screenshot,
    set_text,
    wait_find,
    wait_for,
    window,
)

WIZARD = "New Collection Account"
OAUTH2 = "JMAP account (OAuth 2.0)"
PASSWORD_RESULT = "JMAP account (password)"
CALDAV = "CalDAV server"
MAIL_RECEIVE = "Mail Receive"
MAIL_SEND = "Mail Send"
COLLECTION = "Collection"
ADDRESS = LIVE_USER or "alice@example.com"
DOMAIN = ADDRESS.split("@", 1)[1]
STUB_PORT = 8092

_MULTISTATUS = """<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">{}</D:multistatus>"""
_RESPONSE = """<D:response><D:href>{href}</D:href><D:propstat><D:prop>{props}</D:prop>
<D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"""
_HOME = "/calendars/"
_CALENDAR = _HOME + "personal/"
DNS_PORT = 53
RESOLV_CONF = "/etc/resolv.conf"
# Ports 1 and 2 are closed. A mail source that keeps these servers fails.
SRV_RECORDS = {
    f"_imaps._tcp.{DOMAIN}": (f"mail.{DOMAIN}", 1),
    f"_submission._tcp.{DOMAIN}": (f"mail.{DOMAIN}", 2),
}


def _dns_name(name):
    return b"".join(bytes([len(part)]) + part.encode() for part in name.split(".")) + b"\0"


def _dns_answer(query):
    """Return the answer to one DNS query: an SRV record of SRV_RECORDS, or NXDOMAIN."""
    labels, at = [], 12
    while query[at]:
        labels.append(query[at + 1 : at + 1 + query[at]].decode("ascii", "replace"))
        at += 1 + query[at]
    qtype = struct.unpack("!H", query[at + 1 : at + 3])[0]
    question = query[12 : at + 5]
    record = SRV_RECORDS.get(".".join(labels).lower()) if qtype == 33 else None
    if record is None:
        return query[:2] + struct.pack("!HHHHH", 0x8183, 1, 0, 0, 0) + question
    target, port = record
    rdata = struct.pack("!HHH", 0, 0, port) + _dns_name(target)
    answer = struct.pack("!HHHIH", 0xC00C, 33, 1, 60, len(rdata)) + rdata
    return query[:2] + struct.pack("!HHHHH", 0x8180, 1, 1, 0, 0) + question + answer


def _serve_dns(sock):
    while True:
        try:
            query, peer = sock.recvfrom(512)
            sock.sendto(_dns_answer(query), peer)
        except OSError:
            return
        except (IndexError, struct.error):
            continue


class _CalDavStub(http.server.BaseHTTPRequestHandler):
    """Answer each PROPFIND with one calendar home that holds one calendar."""

    def _send(self, status, body, content_type):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_PROPFIND(self):  # noqa: N802 (the method name is the HTTP verb)
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        responses = [
            _RESPONSE.format(
                href=self.path,
                props="<D:resourcetype><D:collection/></D:resourcetype>"
                f"<C:calendar-home-set><D:href>{_HOME}</D:href></C:calendar-home-set>",
            )
        ]
        if self.path == _HOME and self.headers.get("Depth") == "1":
            responses.append(
                _RESPONSE.format(
                    href=_CALENDAR,
                    props="<D:resourcetype><D:collection/><C:calendar/></D:resourcetype>"
                    "<D:displayname>Personal</D:displayname>"
                    '<C:supported-calendar-component-set><C:comp name="VEVENT"/>'
                    "</C:supported-calendar-component-set>",
                )
            )
        body = _MULTISTATUS.format("".join(responses)).encode()
        self._send(207, body, "application/xml; charset=utf-8")

    def do_OPTIONS(self):  # noqa: N802
        self.send_response(200)
        self.send_header("DAV", "1, 2, calendar-access")
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


def setup():
    say(f"setup: no account; the wizard makes one for {ADDRESS}")


def _read_sources(directory):
    """Return {uid: text} of each source file in `directory`."""
    result = {}
    if os.path.isdir(directory):
        for entry in os.listdir(directory):
            if entry.endswith(".source"):
                with open(os.path.join(directory, entry), encoding="utf-8") as source:
                    result[entry[: -len(".source")]] = source.read()
    return result


def _value(text, group, key):
    """Return the value of `key` in `[group]` of a source, or None."""
    body = re.search(rf"^\[{re.escape(group)}\]$(.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL)
    if not body:
        return None
    found = re.search(rf"^{re.escape(key)}=(.*)$", body.group(1), re.MULTILINE)
    return found.group(1) if found else None


def _collection():
    """Return (uid, text) of the only collection source, or None."""
    found = [(uid, text) for uid, text in _read_sources(SOURCES).items() if "[Collection]" in text]
    if len(found) > 1:
        raise ScenarioFailure(f"{len(found)} collection sources, not 1")
    return found[0] if found else None


def _mail_sources(uid):
    """Return {group: [(source uid, text)]} of the mail sources of collection `uid`.

    Return None until each group has a source. A result that the wizard
    writes into a second source shows as a second entry of its group.
    """
    cache = os.path.join(os.environ.get("XDG_CACHE_HOME", ""), "evolution", "sources", uid)
    found = {"Mail Account": [], "Mail Transport": [], "Mail Identity": []}
    for child, text in sorted({**_read_sources(SOURCES), **_read_sources(cache)}.items()):
        if not re.search(rf"^Parent={re.escape(uid)}$", text, re.MULTILINE):
            continue
        for group, sources in found.items():
            if f"[{group}]" in text:
                sources.append((child, text))
    return found if all(found.values()) else None


def _is_checked(table, prefix):
    text = wait_find("table cell", prefix=prefix, root=table)
    return text.parent.getChildAtIndex(0).getState().contains(pyatspi.STATE_CHECKED)


def _set_checked(table, prefix, enabled):
    """Set the check box of a row with real mouse clicks.

    The "toggle" action of the cell has no effect: the wizard takes the new
    value from the renderer, and the renderer still holds the last drawn
    row. The extents of the check box cell over AT-SPI ignore the indent of
    the row, so click from the left edge of the text towards the left until
    the state changes. A click that misses only selects the row.
    """
    if _is_checked(table, prefix) == enabled:
        return
    text = wait_find("table cell", prefix=prefix, root=table)
    extents = text.queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
    y = extents.y + extents.height // 2
    for offset in range(6, 60, 4):
        pyatspi.Registry.generateMouseEvent(extents.x - offset, y, "b1c")
        try:
            wait_for(lambda: _is_checked(table, prefix) == enabled, f"{prefix!r} set", timeout=1)
        except ScenarioFailure:
            continue
        say(f"row {prefix!r}: enabled={enabled}")
        return
    raise ScenarioFailure(f"no click sets the row {prefix!r} to {enabled}")


def _lone(table, prefix):
    """Return True if `prefix` is the only Collection result.

    The wizard shows no check box for the only result of a group. Its group
    row has the check box that turns it on and off.
    """
    return prefix == PASSWORD_RESULT and not find(table, "table cell", prefix=OAUTH2)


def _is_on(table, prefix):
    if _lone(table, prefix):
        return _is_checked(table, COLLECTION) and _is_checked(table, prefix)
    return _is_checked(table, prefix)


def _turn_on(table, prefix):
    _set_checked(table, COLLECTION if _lone(table, prefix) else prefix, True)


def _expect_ticks(table, expected, step):
    """Fail unless each row prefix of `expected` has its expected check state."""
    found = {prefix: _is_on(table, prefix) for prefix in expected}
    say(f"{step}: {found}")
    wrong = {prefix: on for prefix, on in found.items() if on != expected[prefix]}
    if wrong:
        raise ScenarioFailure(f"{step}: these rows have the wrong check state: {wrong}")


def run():
    # The container has its own /etc/resolv.conf. On a host, the scenario
    # would change the resolver of the whole machine.
    if not os.path.exists("/run/.containerenv"):
        raise ScenarioFailure("this scenario changes /etc/resolv.conf; run it in the container")
    dns = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    dns.bind(("127.0.0.1", DNS_PORT))
    threading.Thread(target=_serve_dns, args=(dns,), daemon=True).start()
    with open(RESOLV_CONF, encoding="utf-8") as resolv:
        saved = resolv.read()
    stub = http.server.ThreadingHTTPServer(("127.0.0.1", STUB_PORT), _CalDavStub)
    threading.Thread(target=stub.serve_forever, daemon=True).start()
    try:
        # Write in place: podman mounts the file, so a rename fails.
        with open(RESOLV_CONF, "w", encoding="utf-8") as resolv:
            resolv.write("nameserver 127.0.0.1\noptions timeout:1 attempts:1\n")
        _run()
    finally:
        with open(RESOLV_CONF, "w", encoding="utf-8") as resolv:
            resolv.write(saved)
        stub.shutdown()
        dns.close()


def _run():
    menu_item("File/New/Collection Account")
    wizard = wait_for(lambda: window(WIZARD), "the collection account wizard")

    details = wait_find("panel", "User details", root=wizard)
    # The Server field is in the closed expander, and comes first in the tree.
    server, address = list(descendants(details, "text"))[:2]
    set_text(address, ADDRESS)
    do_action(wait_find("toggle button", "Advanced Options", root=wizard))
    wait_for(lambda: is_showing(server), "the Server field")
    # Live, the CalDAV stub is not used: the real server has its own CalDAV.
    set_text(server, JMAP_URL if LIVE_USER else f"{JMAP_URL};http://127.0.0.1:{STUB_PORT}")
    do_action(wait_find("button", "Look Up", root=wizard))
    wait_find("label", prefix="Found ", root=wizard, showing=True, timeout=120)
    screenshot("lookup-done")
    next_button = wait_find("button", "Next", root=wizard)
    wait_for(lambda: next_button.getState().contains(pyatspi.STATE_SENSITIVE), "Next sensitive")
    do_action(next_button)

    table = wait_find("tree table", root=wizard, showing=True)
    screenshot("results")
    jmap_result = PASSWORD_RESULT if LIVE_USER else OAUTH2
    others = [MAIL_RECEIVE, MAIL_SEND] + ([] if LIVE_USER else [CALDAV])
    only_jmap = {jmap_result: True, **{other: False for other in others}}
    _expect_ticks(table, only_jmap, "after the lookup")
    for other in others:
        _set_checked(table, other, True)
        _expect_ticks(table, {jmap_result: False, other: True}, f"after {other!r} on")
        _turn_on(table, jmap_result)
        _expect_ticks(table, only_jmap, f"after {jmap_result!r} on again")
    screenshot("results-only-jmap")

    do_action(next_button)
    do_action(wait_find("button", "Finish", root=wizard, showing=True))
    wait_for(lambda: window(WIZARD) is None, "the wizard to close")
    if LIVE_USER:
        answer_question()

    uid, collection = wait_for(_collection, "the collection source")
    backend = _value(collection, "Collection", "BackendName")
    method = _value(collection, "Authentication", "Method")
    say(f"collection: BackendName={backend} Method={method}")
    expected = "none" if LIVE_USER else "JMAP"
    if (backend, method) != ("jmap", expected):
        raise ScenarioFailure(
            f"the collection has BackendName={backend} Method={method}, not jmap and {expected}"
        )
    for key in ("CalendarUrl", "ContactsUrl"):
        if _value(collection, "Collection", key):
            raise ScenarioFailure(f"the JMAP collection has {key}={_value(collection, 'Collection', key)}")

    mail = wait_for(lambda: _mail_sources(uid), "the mail account, transport and identity")
    for group in ("Mail Account", "Mail Transport"):
        for child, text in mail[group]:
            values = (_value(text, group, "BackendName"), _value(text, "Authentication", "Method"))
            say(f"{group} {child}: BackendName={values[0]} Method={values[1]}")
            if values != ("jmap", method):
                raise ScenarioFailure(
                    f"the {group} source {child} has BackendName={values[0]} "
                    f"Method={values[1]}, not jmap and {method}"
                )
        if len(mail[group]) != 1:
            raise ScenarioFailure(f"{len(mail[group])} {group} sources, not 1")

    account = _value(mail["Mail Account"][0][1], "Data Source", "DisplayName")
    wait_for(lambda: folder_cell(account, "Inbox"), f"the Inbox of {account!r} in the folder tree")
    screenshot("mail-folders")
    say(f"the folder tree shows the Inbox of {account!r}")

    oauth2 = "false" if LIVE_USER else "true"
    expect_log(
        rf"collection backend authentication accepted .*uses_oauth2={oauth2}",
        f"the collection signed in, uses_oauth2={oauth2}",
        log="dbus.log",
    )
    for log in ("evolution.log", "dbus.log"):
        failed = re.findall(r"^.*authentication failed.*$", evolution_log(log), re.I | re.M)
        # Evolution signs in the collection two times after the first OAuth 2.0
        # prompt (see FIRST-RUN.md), and EDS cancels the first sign-in.
        # A cancel is not a refused sign-in.
        failed = [line for line in failed if "failure=Client(Cancelled)" not in line]
        if failed:
            raise ScenarioFailure(f"{log} shows:\n" + "\n".join(failed[:5]))
    expect_no_errors()
    expect_no_errors(log="dbus.log")


main(setup, run, mock_args=("--oauth2",))
