# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Shared steps of the scenarios with two Evolutions on the two-server lab."""

import os
import sys
import time
import urllib.parse

from scenario import (
    CALDAV_URL,
    INSTANCE,
    LIVE_PASSWORD,
    LIVE_USER,
    MAIL_IMAP_URL,
    MAIL_SMTP_URL,
    Jmap,
    ScenarioFailure,
    authenticate,
    authentication_request,
    click_at,
    click_button,
    descendants,
    do_action,
    double_click,
    evolution,
    find,
    folder_cells,
    is_showing,
    labelled_field,
    menu_item,
    message_list,
    pyatspi,
    say,
    screenshot,
    set_text,
    text_of,
    wait_find,
    wait_for,
    window,
    write_caldav_calendar,
    write_collection_mail_account,
    write_imap_smtp_account,
)

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "two-server-lab"))
from rawcompare import compare, name, split  # noqa: E402, F401

ACCOUNT = "JMAP two-server"
# The display name of the stock CalDAV calendar (GUI_SCENARIO_CALDAV_URL).
CALDAV_CALENDAR = "CalDAV two-server"
# Delivery between the servers, and the server work on an iMIP mail.
TRANSFER_SECONDS = 180
RETURN_KEY = 0xFF0D
# GUI_SCENARIO_CASES=a,b runs only these cases of a matrix scenario.
CASES = [case for case in os.environ.get("GUI_SCENARIO_CASES", "").split(",") if case]


def wanted(case):
    return not CASES or case in CASES


def setup(identity_name=None, aliases=()):
    if not LIVE_USER:
        raise ScenarioFailure("this scenario needs --live and two servers")
    if MAIL_IMAP_URL:
        # Cyrus names the Sent folder "Sent", Stalwart "Sent Items".
        names = {mailbox.get("role"): name for name, mailbox in server().mailboxes().items()}
        write_imap_smtp_account(ACCOUNT, (identity_name or INSTANCE.capitalize(), LIVE_USER),
                                LIVE_USER, MAIL_IMAP_URL, MAIL_SMTP_URL,
                                sent=names.get("sent", "Sent"), drafts=names.get("drafts", "Drafts"))
        if CALDAV_URL:
            write_caldav_calendar(CALDAV_CALENDAR, LIVE_USER, CALDAV_URL, LIVE_USER)
        say(f"setup: {INSTANCE} is {LIVE_USER} on IMAP and SMTP"
            + (" and CalDAV" if CALDAV_URL else ""))
        return
    write_collection_mail_account(
        ACCOUNT,
        identity=(identity_name or INSTANCE.capitalize(), LIVE_USER),
        user=LIVE_USER,
        calendar=True,
        aliases=aliases,
        book=True,
    )
    say(f"setup: {INSTANCE} is {LIVE_USER}")


# The stock SMTP transport signs in (GUI_SCENARIO_MAIL_SMTP_URL with a user).
SMTP_SIGNS_IN = bool(MAIL_SMTP_URL and urllib.parse.urlsplit(MAIL_SMTP_URL).username)


def composer_closed(title):
    """Return True once the composer `title` is gone.

    With SMTP that signs in, Evolution asks for the password of the first send
    while the composer is still open; answer it. The dialog stores the password.
    """
    if SMTP_SIGNS_IN and authentication_request() is not None:
        authenticate(LIVE_PASSWORD, remember=True)
        say("gave the SMTP password")
    return window(title) is None


def server():
    return Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)


def caldav_reconnect():
    """Return the Reconnect button of the alert about the CalDAV calendar, or None.

    Evolution does not ask for the password of a new CalDAV calendar: it shows
    "Failed to connect" with HTTP error 401. Reconnect asks for the password.
    """
    for bar in descendants(evolution(), "info bar"):
        if is_showing(bar) and any(CALDAV_CALENDAR in (text_of(label) or "")
                                   for label in descendants(bar, "label")):
            return find(bar, "button", "Reconnect", showing=True)
    return None


def answer_passwords():
    """Answer each password dialog, until none shows for 15 seconds.

    With a CalDAV calendar, wait until its password was given.
    """
    quiet_since = time.monotonic()
    caldav_done = not CALDAV_URL
    while time.monotonic() - quiet_since < 15 or (
            not caldav_done and time.monotonic() - quiet_since < 90):
        for title in ("Mail authentication request", "Authentication request",
                      "Calendar authentication request"):
            if authentication_request(title) is not None:
                if title == "Calendar authentication request":
                    caldav_done = True
                authenticate(LIVE_PASSWORD, remember=True, title=title)
                quiet_since = time.monotonic()
        button = caldav_reconnect() if CALDAV_URL else None
        if button is not None:
            click_at(button)
            say("clicked 'Reconnect' of the CalDAV calendar")
            quiet_since = time.monotonic()
        time.sleep(0.5)
    if not caldav_done:
        raise ScenarioFailure("Evolution did not ask for the password of the CalDAV calendar")


# Mail on the server.


def copies(jmap, subject, role="inbox", properties=()):
    """Return the messages of the mailbox with `role` whose subject is exactly `subject`.

    The subject filter of RFC 8621 4.4.1 is fuzzy, so compare exactly.
    """
    box = jmap.mailbox_id(role)
    found = jmap.call("Email/query", {"filter": {"subject": subject, "inMailbox": box}})["ids"]
    if not found:
        return []
    wanted_properties = ["subject", "blobId", "threadId", "messageId", "from", "to", *properties]
    emails = jmap.call("Email/get", {"ids": found, "properties": wanted_properties})["list"]
    return [email for email in emails if email["subject"] == subject]


def one_copy(jmap, subject, role="inbox", properties=(), timeout=TRANSFER_SECONDS):
    """Wait until the mailbox with `role` has `subject`, then return its one copy."""
    wait_for(lambda: copies(jmap, subject, role), f"{subject!r} in {role} of {INSTANCE}",
             timeout=timeout)
    # Stalwart's query can miss a message for a moment after delivery.
    found, ones = [], 0
    for _ in range(15):
        time.sleep(1)
        found = copies(jmap, subject, role, properties)
        ones = ones + 1 if len(found) == 1 else 0
        if ones == 2 or len(found) > 1:
            break
    if len(found) != 1:
        raise ScenarioFailure(f"{role} of {INSTANCE} has {len(found)} copies of {subject!r}")
    return found[0]


# Calendars on the server.


def calendar_name(jmap):
    """Return the name of the default calendar of the account in Evolution."""
    if CALDAV_URL:
        return CALDAV_CALENDAR
    calendars = jmap.call("Calendar/get", {"ids": None})["list"]
    for calendar in calendars:
        if calendar.get("isDefault"):
            return calendar["name"]
    return calendars[0]["name"]


def events_titled(jmap, title):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if not ids:
        return []
    # All properties: Cyrus 3.13 rejects "recurrenceRules" (RFC 8984) in a property list.
    found = jmap.call("CalendarEvent/get", {"ids": ids})
    return [event for event in found["list"] if event.get("title") == title]


def status_of(event, address):
    """Return the participationStatus of `address` in `event`, or None."""
    for participant in (event.get("participants") or {}).values():
        email = participant.get("email") or participant.get("calendarAddress") or ""
        if email.removeprefix("mailto:").lower() == address.lower():
            return participant.get("participationStatus") or "needs-action"
    return None


def one_event(jmap, title):
    events = events_titled(jmap, title)
    if len(events) != 1:
        raise ScenarioFailure(f"{len(events)} events {title!r} on the server of {INSTANCE}")
    return events[0]


def remove_event(jmap, title):
    """Remove the meeting from the server, with no message to the other side.

    Cyrus 3.13 sends a decline when the argument is absent, so give it.
    """
    for event in events_titled(jmap, title):
        jmap.call("CalendarEvent/set", {"destroy": [event["id"]], "sendSchedulingMessages": False})
        say(f"server: removed {title!r}")


# Evolution.


def wait_in_list(subject, timeout=TRANSFER_SECONDS):
    """Wait until the message list shows `subject`.

    Push is off for a Cyrus account, so refresh the folder while waiting.
    """
    deadline = time.monotonic() + timeout
    while find(message_list(), "table cell", subject) is None:
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"timed out after {timeout}s: {subject!r} in the message list")
        menu_item("Folder/Refresh")
        time.sleep(10)


def attendee_status(editor, address):
    """Return the Status cell text of `address` in the attendee table of `editor`."""
    for table in descendants(editor, "table"):
        names = [cell.name for cell in descendants(table, "table cell", max_depth=1)]
        if address in names and len(names) >= names.index(address) + 4:
            return names[names.index(address) + 3]
    return None


def banner(prefix):
    """Return the showing text of the invitation that starts with `prefix`, or None."""
    for node in descendants(evolution(), "section"):
        try:
            text = text_of(node)
        except Exception:  # noqa: BLE001
            continue
        if text.startswith(prefix) and is_showing(node):
            return text
    return None


def pick_calendar(calendar):
    """Pick `calendar` in the list of the invitation, by typing its name.

    The list is an HTML select. Its popup is not in the AT-SPI tree, but a
    closed select takes the typed start of an option.
    """
    combo = wait_for(lambda: find(evolution(), "combo box", "Calendar:", showing=True),
                     "the calendar list of the invitation")
    combo.queryComponent().grabFocus()
    time.sleep(0.5)
    pyatspi.Registry.generateKeyboardEvent(0, calendar[:8], pyatspi.KEY_STRING)
    time.sleep(1)
    say(f"typed {calendar[:8]!r} in the calendar list")


def create_meeting(jmap, peer, summary, calendar, occurrences=None):
    """Make a meeting with `peer` in `calendar` in the editor; return the server event.

    `peer` is one address or a list. With `occurrences`, the meeting repeats
    daily that many times.
    """
    peers = [peer] if isinstance(peer, str) else list(peer)
    menu_item("File/New/Meeting")
    editor = wait_for(lambda: window("Meeting"), "the meeting editor")
    set_text(wait_for(lambda: labelled_field(editor, "Summary:"), "the Summary field"), summary)
    combo = wait_for(lambda: find(editor, "combo box", prefix="    "), "the calendar of the meeting")
    if combo.name.strip() != calendar:
        raise ScenarioFailure(f"the meeting goes to {combo.name.strip()!r}, not {calendar!r}")
    for address in peers:
        do_action(wait_find(None, "Add", root=editor))
        time.sleep(1)
        pyatspi.Registry.generateKeyboardEvent(0, address, pyatspi.KEY_STRING)
        pyatspi.Registry.generateKeyboardEvent(RETURN_KEY, None, pyatspi.KEY_SYM)
        wait_for(lambda: attendee_status(editor, address) == "Needs Action",
                 f"{address} in the attendee list")
    if occurrences:
        set_daily_recurrence(editor, occurrences)
    screenshot("meeting-editor")
    click_button(editor, "Save and Close")
    wait_for(lambda: window("Meeting") is None, "the meeting editor closes")
    event = wait_for(lambda: (events_titled(jmap, summary) or [None])[0], "the meeting on the server")
    for address in peers:
        say(f"server: {summary!r} has {address} as {status_of(event, address)!r}")
    return event


def set_daily_recurrence(editor, occurrences):
    """Make the meeting in `editor` repeat daily, `occurrences` times, on its Recurrence page."""
    click_at(wait_for(lambda: find(editor, "page tab", "Recurrence"), "the Recurrence page"))
    check = wait_for(lambda: find(editor, "check box", "This appointment recurs", showing=True),
                     "the recurrence check box")
    do_action(check)
    # The page starts at "every 1 day(s) for 2 occurrences"; the count is the spin with 2.
    count = wait_for(lambda: next((node for node in descendants(editor, "spin button")
                                   if is_showing(node) and node.queryValue().currentValue == 2),
                                  None), "the occurrence count")
    count.queryValue().currentValue = float(occurrences)
    say(f"the meeting repeats daily, {occurrences} times")
    screenshot("recurrence-page")


def open_meeting(summary):
    """Open the editor of the meeting `summary` in the calendar view; return its title."""
    item = wait_find("Calendar Event", prefix=f"Calendar Event: Summary is {summary}", showing=True)
    double_click(item)
    title = f"Meeting — {summary}"
    wait_for(lambda: window(title), "the meeting editor")
    return title


def expect_editor_status(summary, peer, status, timeout=TRANSFER_SECONDS):
    """Open the meeting until its editor shows `peer` with `status` ("Accepted", ...)."""
    deadline = time.monotonic() + timeout
    while True:
        title = open_meeting(summary)
        shown = wait_for(lambda: attendee_status(window(title), peer), f"{peer} in the attendee list")
        say(f"the editor shows {peer} as {shown!r}")
        if shown == status:
            screenshot(status.lower())
        menu_item("File/Close", title)
        wait_for(lambda: window(title) is None, "the meeting editor closes")
        if shown == status:
            return
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"the editor of {INSTANCE} shows {peer} as {shown!r}, not {status}")
        time.sleep(5)


# Shared folders in the folder tree.


def owner_heading(alice_jmap, dave):
    """Return the name of dave's heading under "Shared" in alice's folder tree."""
    return alice_jmap._session()["accounts"][dave.account_id]["name"]


def cell_after(cells, heading, folder):
    """Return the first cell named `folder` after the cell `heading` in `cells`, or None."""
    names = [cell.name for cell in cells]
    starts = [i for i, name in enumerate(names) if name == heading or name.startswith(f"{heading} (")]
    if not starts:
        return None
    for cell in cells[starts[0] + 1:]:
        if cell.name == folder or cell.name.startswith(f"{folder} ("):
            return cell
    return None


def expand(cell):
    if not cell.getState().contains(pyatspi.STATE_EXPANDED):
        do_action(cell, "expand or contract")
        time.sleep(1)


def shared_cell(heading, folder):
    cells = folder_cells(ACCOUNT)
    root = next((cell for cell in cells if cell.name == "Shared"), None)
    if root is None:
        return None
    expand(root)
    owner = cell_after(folder_cells(ACCOUNT), "Shared", heading)
    if owner is None:
        return None
    expand(owner)
    return cell_after(folder_cells(ACCOUNT), heading, folder)


def select_shared(heading, folder):
    cell = wait_for(lambda: shared_cell(heading, folder), f"{folder!r} of {heading!r} in the folder tree",
                    timeout=120)
    cell.queryComponent().grabFocus()
    time.sleep(2)
    say(f"selected the shared folder {folder!r} of {heading!r}")
