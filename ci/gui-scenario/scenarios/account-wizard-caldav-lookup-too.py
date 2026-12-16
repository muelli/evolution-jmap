# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the wizard keeps a JMAP account when a CalDAV lookup also matches.

A server such as Stalwart also serves CalDAV and CardDAV. Then the CalDAV
lookups of Evolution (by `.well-known` or by SRV records) also find the
server, and the wizard turns on their result next to the JMAP result. The
wizard writes all results that are on into the same collection source, in
the order of the list. The result that comes last sets the backend.

The mock has no CalDAV, so this scenario serves a small CalDAV stub with one
calendar on CALDAV_PORT. The Server field names the mock first and the stub
second: the JMAP lookup uses only the first entry, and the CalDAV/CardDAV
lookup tries each entry.

The scenario keeps all lookups on, as a user does. It does these steps in
File > New > Collection Account:

1. Enter the address and both servers, and look up.
2. The JMAP OAuth 2.0 result and the CalDAV result are both on.
3. Finish with these defaults.
4. The collection must have `BackendName=jmap` and `Method=JMAP`. With
   `BackendName=webdav`, the account is not a JMAP account, and it asks
   for a password.
5. No password question shows.
"""

import http.server
import os
import re
import threading
import time

import pyatspi

from scenario import (
    JMAP_URL,
    SOURCES,
    ScenarioFailure,
    descendants,
    do_action,
    evolution,
    find,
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
CALDAV = "CalDAV server"
ADDRESS = "alice@example.com"
CALDAV_PORT = 8091

_MULTISTATUS = """<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">{}</D:multistatus>"""
_RESPONSE = """<D:response><D:href>{href}</D:href><D:propstat><D:prop>{props}</D:prop>
<D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"""
_HOME = "/calendars/"
_CALENDAR = _HOME + "personal/"


class _CalDavStub(http.server.BaseHTTPRequestHandler):
    """Answer each PROPFIND with one calendar home that holds one calendar."""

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
        self.send_response(207)
        self.send_header("Content-Type", "application/xml; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_OPTIONS(self):  # noqa: N802
        self.send_response(200)
        self.send_header("DAV", "1, 2, calendar-access")
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


def setup():
    say(f"setup: no account; the wizard makes one for {ADDRESS}")


def _collections():
    """Return the text of each collection source in SOURCES."""
    texts = []
    if os.path.isdir(SOURCES):
        for entry in os.listdir(SOURCES):
            if entry.endswith(".source"):
                with open(os.path.join(SOURCES, entry), encoding="utf-8") as source:
                    text = source.read()
                if "[Collection]" in text:
                    texts.append(text)
    return texts


def _value(text, group, key):
    """Return the value of `key` in `[group]` of a source, or None."""
    body = re.search(rf"^\[{re.escape(group)}\]$(.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL)
    if not body:
        return None
    found = re.search(rf"^{re.escape(key)}=(.*)$", body.group(1), re.MULTILINE)
    return found.group(1) if found else None


def _is_checked(table, prefix):
    text = wait_find("table cell", prefix=prefix, root=table)
    return text.parent.getChildAtIndex(0).getState().contains(pyatspi.STATE_CHECKED)


def _password_dialog():
    """Return a showing window of Evolution with a password field, or None."""
    app = evolution()
    if app is None:
        return None
    for i in range(app.childCount):
        candidate = app.getChildAtIndex(i)
        if is_showing(candidate) and find(candidate, "password text", showing=True):
            return candidate
    return None


def run():
    stub = http.server.ThreadingHTTPServer(("127.0.0.1", CALDAV_PORT), _CalDavStub)
    threading.Thread(target=stub.serve_forever, daemon=True).start()

    menu_item("File/New/Collection Account")
    wizard = wait_for(lambda: window(WIZARD), "the collection account wizard")

    details = wait_find("panel", "User details", root=wizard)
    # The Server field is in the closed expander, and comes first in the tree.
    server, address = list(descendants(details, "text"))[:2]
    set_text(address, ADDRESS)
    do_action(wait_find("toggle button", "Advanced Options", root=wizard))
    wait_for(lambda: is_showing(server), "the Server field")
    set_text(server, f"{JMAP_URL};http://127.0.0.1:{CALDAV_PORT}")
    do_action(wait_find("button", "Look Up", root=wizard))
    wait_find("label", prefix="Found 3 candidates", root=wizard, showing=True)
    screenshot("lookup-done")
    next_button = wait_find("button", "Next", root=wizard)
    wait_for(lambda: next_button.getState().contains(pyatspi.STATE_SENSITIVE), "Next sensitive")
    do_action(next_button)

    table = wait_find("tree table", root=wizard, showing=True)
    screenshot("results")
    if not _is_checked(table, OAUTH2):
        raise ScenarioFailure("the JMAP OAuth 2.0 result is not on by default")
    say(f"results: JMAP OAuth 2.0 on, {CALDAV!r} on={_is_checked(table, CALDAV)}")

    do_action(next_button)
    do_action(wait_find("button", "Finish", root=wizard, showing=True))
    wait_for(lambda: window(WIZARD) is None, "the wizard to close")

    collections = wait_for(_collections, "the collection source")
    if len(collections) != 1:
        raise ScenarioFailure(f"{len(collections)} collection sources, not 1")
    backend = _value(collections[0], "Collection", "BackendName")
    method = _value(collections[0], "Authentication", "Method")
    say(f"collection: BackendName={backend} Method={method}")
    if (backend, method) != ("jmap", "JMAP"):
        raise ScenarioFailure(
            f"the collection has BackendName={backend} Method={method}, not jmap and JMAP"
        )
    # The mock approves the OAuth 2.0 sign-in at once. A password question
    # would show within these seconds.
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if _password_dialog() is not None:
            screenshot("password-question")
            raise ScenarioFailure("the OAuth 2.0 account asks for a password")
        time.sleep(0.5)
    screenshot("no-password-question")
    stub.shutdown()


main(setup, run, mock_args=("--oauth2",))
