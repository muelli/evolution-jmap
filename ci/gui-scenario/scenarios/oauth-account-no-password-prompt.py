# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: an OAuth 2.0 account never asks for a password.

The account setup writes `[Authentication] Method=JMAP` on an account whose
server publishes OAuth metadata. The collection backend binds that method
onto every child. A calendar of such an account that has no access token
must start the OAuth 2.0 sign-in, never the password dialog.

This scenario writes such an account, as the account setup leaves it, with no
token in the secret store. The mock (`--oauth2`) approves the sign-in at once,
so the sign-in window completes with no user. Then the account finds its
calendars. The scenario fails if a dialog with a password field appears, or
if no calendar of the account shows. The mock needs the bearer token that its
token endpoint gives, so no request without a token succeeds.
"""

import time

from scenario import (
    MOCK_PORT,
    ScenarioFailure,
    descendants,
    evolution,
    is_showing,
    main,
    say,
    screenshot,
    write_source,
)

ACCOUNT = "JMAP OAuth scenario"
USER = "alice@example.com"
# The calendar that jmap-mockd seeds. "On This Computer" has one of the same name.
CALENDAR = "Personal"
ORIGIN = f"http://127.0.0.1:{MOCK_PORT}"
WAIT_SECONDS = 60

CONNECTION = f"""[Authentication]
Host=127.0.0.1
Port={MOCK_PORT}
User={USER}
Method=JMAP

[Security]
Method=none
"""

# The client registration as the account setup writes it after RFC 8414
# discovery and RFC 7591 registration against jmap-mockd --oauth2.
REGISTRATION = f"""[JMAP OAuth2]
ClientId=jmap-mockd-oauth2-client
AuthorizationEndpoint={ORIGIN}/oauth/authorize
TokenEndpoint={ORIGIN}/oauth/token
RedirectUri={ORIGIN}/oauth/callback
Scope=
"""


def setup():
    write_source(
        "oauth-collection",
        f"""[Data Source]
DisplayName={ACCOUNT}
Enabled=true

[Collection]
BackendName=jmap
Identity={USER}
ContactsEnabled=false
CalendarEnabled=true
MailEnabled=false

{CONNECTION}
{REGISTRATION}""",
    )
    say("setup: OAuth 2.0 account written, no token stored")


def _password_dialogs():
    """Return the titles of the showing dialogs that have a password field."""
    app = evolution()
    if app is None:
        return []
    titles = []
    for i in range(app.childCount):
        window = app.getChildAtIndex(i)
        if window is None or window.getRoleName() not in ("dialog", "alert"):
            continue
        if any(True for _ in descendants(window, "password text")):
            titles.append(window.name)
    return titles


def _calendar_cells():
    """The number of showing "Personal" cells: the local one and the mock's."""
    app = evolution()
    if app is None:
        return 0
    return sum(1 for cell in descendants(app, "table cell") if cell.name == CALENDAR and is_showing(cell))


def run():
    calendar_seen = False
    unread = None
    deadline = time.monotonic() + WAIT_SECONDS
    while time.monotonic() < deadline:
        try:
            titles = _password_dialogs()
            cells = 0 if calendar_seen else _calendar_cells()
            unread = None
        except Exception as error:  # noqa: BLE001
            # The sign-in window closes while this reads it. A password dialog
            # stays open, so the next round finds it.
            titles, cells, unread = [], 0, error
            say(f"a window went away: {error!r}")
        if titles:
            screenshot("password-dialog")
            raise ScenarioFailure(f"an OAuth 2.0 account asked for a password: {titles}")
        if cells >= 2:
            calendar_seen = True
            say(f"the calendar {CALENDAR!r} of the account shows")
        time.sleep(1)
    screenshot("no-password-dialog")
    if unread is not None:
        raise ScenarioFailure(f"the windows were not readable at the end: {unread!r}")
    if not calendar_seen:
        raise ScenarioFailure(f"the calendar {CALENDAR!r} of the account never showed")
    say(f"no password dialog in {WAIT_SECONDS} s")


main(setup, run, component="calendar", mock_args=("--oauth2", "--bearer", "mock-access-token"))
