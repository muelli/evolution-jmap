# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: two Evolutions on two servers send each other mail and a meeting.

Two instances run at the same time: alice on the first server
(GUI_SCENARIO_JMAP_URL) and bob on the second (GUI_SCENARIO_JMAP_URL_2). The
servers deliver to each other over SMTP, as in the two-server lab
(docs/two-server-lab.md). Each account is a collection with mail and
calendars. The steps:

1. Alice writes a message to bob in the composer and sends it. Bob's message
   list shows it, and bob's server has one copy in the Inbox.
2. Alice makes a meeting in her server calendar with bob as attendee and
   saves it. Her server sends the invitation. Bob opens the invitation mail,
   picks his server calendar and clicks Accept. Bob's server then has one
   copy of the event, with bob accepted.
3. Alice's server gets the reply. Alice's event editor shows bob as
   "Accepted".

A subject has a tag of the run, so old mail does not match.
"""

import time

from scenario import (
    INSTANCE,
    LIVE_PASSWORD,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    authenticate,
    authentication_request,
    click_button,
    descendants,
    do_action,
    double_click,
    evolution,
    expect_no_errors,
    find,
    is_showing,
    labelled_field,
    main,
    menu_item,
    message_list,
    pyatspi,
    say,
    screenshot,
    select_folder,
    select_message,
    select_source,
    set_text,
    tell,
    text_of,
    wait_find,
    wait_for,
    wait_peer,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP two-server"
TAG = str(int(time.time()))
# Delivery between the servers, and the server work on an iMIP mail.
TRANSFER_SECONDS = 180
RETURN_KEY = 0xFF0D


def setup():
    if not LIVE_USER:
        raise ScenarioFailure("this scenario needs --live and two servers")
    write_collection_mail_account(
        ACCOUNT, identity=(INSTANCE.capitalize(), LIVE_USER), user=LIVE_USER, calendar=True
    )
    say(f"setup: {INSTANCE} is {LIVE_USER}")


def server():
    return Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)


def answer_passwords():
    """Answer each password dialog, until none shows for 15 seconds."""
    quiet_since = time.monotonic()
    while time.monotonic() - quiet_since < 15:
        for title in ("Mail authentication request", "Authentication request"):
            if authentication_request(title) is not None:
                authenticate(LIVE_PASSWORD, remember=True, title=title)
                quiet_since = time.monotonic()
        time.sleep(0.5)


def calendar_name(jmap):
    """Return the name of the default calendar of the account."""
    calendars = jmap.call("Calendar/get", {"ids": None})["list"]
    for calendar in calendars:
        if calendar.get("isDefault"):
            return calendar["name"]
    return calendars[0]["name"]


def events_titled(jmap, title):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if not ids:
        return []
    found = jmap.call("CalendarEvent/get", {"ids": ids, "properties": ["title", "participants"]})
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
    """Remove the meeting from the server, with no message to the other side."""
    event_id = one_event(jmap, title)["id"]
    jmap.call("CalendarEvent/set", {"destroy": [event_id]})
    say(f"server: removed {title!r}")


def attendee_status(editor, address):
    """Return the Status cell text of `address` in the attendee table of `editor`."""
    for table in descendants(editor, "table"):
        names = [cell.name for cell in descendants(table, "table cell", max_depth=1)]
        if address in names and len(names) >= names.index(address) + 4:
            return names[names.index(address) + 3]
    return None


def alice():
    jmap = server()
    peer = wait_peer("address")

    subject = f"Hello from alice {TAG}"
    menu_item("File/New/Mail Message")
    composer = wait_for(lambda: window("Compose Message"), "the composer window")
    set_text(wait_for(lambda: find(composer, "text", "To:"), "the To field"), peer)
    set_text(wait_for(lambda: labelled_field(composer, "Subject:"), "the Subject field"), subject)
    wait_for(lambda: window(subject), f"the composer title shows {subject!r}")
    screenshot("composer")
    sent_at = time.time()
    menu_item("File/Send", subject)
    wait_for(lambda: window(subject) is None, "the composer closes")
    tell("mail-sent", subject)
    seen = float(wait_peer("mail-seen", timeout=TRANSFER_SECONDS))
    say(f"bob saw the message {seen - sent_at:.1f} s after Send")

    calendar = calendar_name(jmap)
    select_source(calendar)
    summary = f"Two-server meeting {TAG}"
    menu_item("File/New/Meeting")
    editor = wait_for(lambda: window("Meeting"), "the meeting editor")
    set_text(wait_for(lambda: labelled_field(editor, "Summary:"), "the Summary field"), summary)
    combo = wait_for(lambda: find(editor, "combo box", prefix="    "), "the calendar of the meeting")
    if combo.name.strip() != calendar:
        raise ScenarioFailure(f"the meeting goes to {combo.name.strip()!r}, not {calendar!r}")
    do_action(wait_find(None, "Add", root=editor))
    time.sleep(1)
    pyatspi.Registry.generateKeyboardEvent(0, peer, pyatspi.KEY_STRING)
    pyatspi.Registry.generateKeyboardEvent(RETURN_KEY, None, pyatspi.KEY_SYM)
    wait_for(lambda: attendee_status(editor, peer) == "Needs Action", f"{peer} in the attendee list")
    screenshot("meeting-editor")
    click_button(editor, "Save and Close")
    wait_for(lambda: window("Meeting") is None, "the meeting editor closes")
    event = wait_for(lambda: (events_titled(jmap, summary) or [None])[0], "the meeting on the server")
    say(f"server: the meeting has {peer} as {status_of(event, peer)!r}")
    invited_at = time.time()
    tell("invite-sent", summary)

    wait_peer("accepted", timeout=TRANSFER_SECONDS * 2)
    wait_for(lambda: status_of(one_event(jmap, summary), peer) == "accepted",
             f"{peer} accepted on the server of alice", timeout=TRANSFER_SECONDS)
    say(f"server: {peer} accepted, {time.time() - invited_at:.1f} s after the invitation")
    expect_accepted(summary, peer)
    say(f"the editor shows {peer} as Accepted, {time.time() - invited_at:.1f} s after the invitation")
    expect_no_errors()
    expect_no_errors("dbus.log")
    remove_event(jmap, summary)


def expect_accepted(summary, peer):
    """Open the meeting until its editor shows `peer` as Accepted."""
    deadline = time.monotonic() + TRANSFER_SECONDS
    title = f"Meeting — {summary}"
    while True:
        item = wait_find("Calendar Event", prefix=f"Calendar Event: Summary is {summary}",
                         showing=True)
        double_click(item)
        editor = wait_for(lambda: window(title), "the meeting editor")
        status = wait_for(lambda: attendee_status(editor, peer), f"{peer} in the attendee list")
        say(f"the editor shows {peer} as {status!r}")
        if status == "Accepted":
            screenshot("accepted")
        menu_item("File/Close", title)
        wait_for(lambda: window(title) is None, "the meeting editor closes")
        if status == "Accepted":
            return
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"the editor of alice shows {peer} as {status!r}, not Accepted")
        time.sleep(5)


def bob():
    jmap = server()
    peer = wait_peer("address")

    subject = wait_peer("mail-sent", timeout=TRANSFER_SECONDS)
    select_folder(ACCOUNT, "Inbox")
    wait_for(lambda: find(message_list(), "table cell", subject),
             f"{subject!r} in the Inbox", timeout=TRANSFER_SECONDS)
    tell("mail-seen", str(time.time()))
    screenshot("mail-seen")
    inbox = jmap.mailbox_id("inbox")
    found = jmap.call("Email/query", {"filter": {"subject": subject, "inMailbox": inbox}})["ids"]
    emails = jmap.call("Email/get", {"ids": found, "properties": ["subject", "from"]})["list"]
    copies = [email for email in emails if email["subject"] == subject]
    if len(copies) != 1 or copies[0]["from"][0]["email"] != peer:
        raise ScenarioFailure(f"the Inbox of bob has {copies}, not one message from {peer}")
    say(f"server: one copy of {subject!r} from {peer} in the Inbox")

    summary = wait_peer("invite-sent", timeout=TRANSFER_SECONDS)
    cell = wait_for(
        lambda: next((cell for cell in descendants(message_list(), "table cell")
                      if summary in (cell.name or "")), None),
        "the invitation in the Inbox", timeout=TRANSFER_SECONDS)
    say(f"the message list shows {cell.name!r}")
    select_message(cell.name)
    accept = wait_for(lambda: find(evolution(), None, "Accept", showing=True), "the Accept button")
    calendar = calendar_name(jmap)
    pick_calendar(calendar)
    screenshot("invitation")
    do_action(accept)
    say("clicked 'Accept'")
    note = wait_for(lambda: banner("Sent to calendar"), "the note of the invitation")
    say(f"the invitation says {note!r}")
    if calendar not in note or "accepted" not in note:
        raise ScenarioFailure(f"the meeting did not go to {calendar!r} as accepted")
    screenshot("accepted")
    wait_for(lambda: status_of(one_event(jmap, summary), LIVE_USER) == "accepted",
             "bob accepted on the server of bob")
    say("server: one copy of the meeting, bob accepted")
    tell("accepted")
    expect_no_errors()
    expect_no_errors("dbus.log")
    remove_event(jmap, summary)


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


def run():
    answer_passwords()
    tell("address", LIVE_USER)
    if INSTANCE == "alice":
        alice()
    else:
        bob()


main(setup, run, component={"alice": "calendar", "bob": "mail"}, instances=("alice", "bob"))
