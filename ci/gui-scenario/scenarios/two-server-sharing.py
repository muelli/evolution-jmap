# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a shared calendar and address book of the two-server lab, in two Evolutions.

Alice (GUI_SCENARIO_JMAP_URL) and a colleague on her server
(GUI_SCENARIO_COLLEAGUE_USER, "dave") use the same server. Bob
(GUI_SCENARIO_JMAP_URL_2) is on the other server. Before Evolution starts,
dave shares his default calendar and his default address book with alice
(Editor, Read and write) and adds bob to his address book, so that his
server files an invitation of bob in his calendar.

1. Alice's Evolution shows dave's calendar.
2. Bob invites dave to a meeting in his Evolution. Dave's server has one
   copy, and alice's Evolution shows the meeting in dave's calendar. No
   copy goes to alice's own calendar. If push does not show it in
   PUSH_SECONDS (Stalwart pushes no change of a shared account), the case
   fails and alice refreshes dave's calendar from its context menu.
3. Alice opens the context menu of the meeting in her calendar view. In
   dave's account, the server names alice as the participant identity, so
   Evolution offers no Accept for dave (the transcript names the items).
   Dave stays "needs-action" on both servers. If Evolution offers Accept,
   alice clicks it, and bob's server must show dave as accepted.
4. Alice adds an appointment to dave's calendar in her Evolution. Dave's
   server has one copy, and alice's own calendar has none.
5. Alice's Evolution shows dave's address book. She adds a contact there.
   Dave's server has one copy, and alice's own address book has none.

At the end, dave removes the shares, the card, the contact and the events.

GUI_SCENARIO_CASES=invite, =appointment or =book runs only that case.
"""

import os
import time

from scenario import (
    INSTANCE,
    LIVE_PASSWORD,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    click_at,
    click_button,
    descendants,
    evolution,
    expect_no_errors,
    find,
    is_showing,
    labelled_by_name,
    labelled_field,
    main,
    menu_item,
    pyatspi,
    right_click,
    say,
    screenshot,
    select_source,
    set_text,
    source_cell,
    tell,
    wait_for,
    wait_peer,
    window,
)
from two_server import (
    TRANSFER_SECONDS,
    answer_passwords,
    calendar_name,
    create_meeting,
    events_titled,
    remove_event,
    server,
    setup,
    status_of,
    wanted,
)

ESCAPE_KEY = 0xFF1B
TAG = str(int(time.time()))
MEETING = f"Meeting in a shared calendar {TAG}"
APPOINTMENT = f"Appointment in a shared calendar {TAG}"
CONTACT_NAME = f"Shared Book Contact {TAG}"
COLLEAGUE = os.environ.get("GUI_SCENARIO_COLLEAGUE_USER", "")
COLLEAGUE_PASSWORD = os.environ.get("GUI_SCENARIO_COLLEAGUE_PASSWORD", "")
PRINCIPALS = "urn:ietf:params:jmap:principals"
OWNER = "urn:ietf:params:jmap:principals:owner"
# The rights of the Editor level of the jmap-ui Sharing page.
CAL_EDITOR = {"mayReadFreeBusy": True, "mayReadItems": True, "mayWriteOwn": True,
              "mayRSVP": True, "mayWriteAll": True, "mayUpdatePrivate": True}
# The rights of the Read and write level of the jmap-ui Sharing page, for an address book.
BOOK_EDITOR = {"mayRead": True, "mayWrite": True}
# The time in which a change of dave's calendar reaches alice by push.
PUSH_SECONDS = 60
FAILURES = []


def failed(case, detail):
    FAILURES.append(case)
    say(f"FAIL: {case}: {detail}")


def colleague():
    if not COLLEAGUE:
        raise ScenarioFailure("this scenario needs GUI_SCENARIO_COLLEAGUE_USER")
    return Jmap(user=COLLEAGUE, password=COLLEAGUE_PASSWORD, rebase=True)


def principal_of(jmap):
    session = jmap._session()
    return session["accounts"][jmap.account_id]["accountCapabilities"][OWNER]["principalId"]


def default_calendar(jmap):
    calendars = jmap.call("Calendar/get", {"ids": None})["list"]
    return next((c for c in calendars if c.get("isDefault")), calendars[0])


def share(dave, alice_principal, rights):
    calendar = default_calendar(dave)
    result = dave.call("Calendar/set", {"update": {
        calendar["id"]: {f"shareWith/{alice_principal}": rights}}}, extra_using=(PRINCIPALS,))
    if result.get("notUpdated"):
        raise ScenarioFailure(f"dave could not change the share: {result['notUpdated']}")
    return calendar


def share_book(dave, alice_principal, rights):
    book = default_book(dave)
    result = dave.call("AddressBook/set", {"update": {
        book["id"]: {f"shareWith/{alice_principal}": rights}}}, extra_using=(PRINCIPALS,))
    if result.get("notUpdated"):
        raise ScenarioFailure(f"dave could not change the book share: {result['notUpdated']}")
    return book


def cards_of(dave, address):
    ids = dave.call("ContactCard/query", {})["ids"]
    if not ids:
        return []
    cards = dave.call("ContactCard/get", {"ids": ids})["list"]
    return [card["id"] for card in cards
            if any(e.get("address") == address for e in (card.get("emails") or {}).values())]


def cards_named(dave, full_name):
    ids = dave.call("ContactCard/query", {})["ids"]
    if not ids:
        return []
    cards = dave.call("ContactCard/get", {"ids": ids})["list"]
    return [card["id"] for card in cards if (card.get("name") or {}).get("full") == full_name]


def setup_sharing():
    setup()
    if INSTANCE != "alice":
        return
    dave = colleague()
    alice_principal = principal_of(server())
    calendar = share(dave, alice_principal, CAL_EDITOR)
    say(f"setup: {COLLEAGUE} shares {calendar['name']!r} with {LIVE_USER} (Editor)")
    book = share_book(dave, alice_principal, BOOK_EDITOR)
    say(f"setup: {COLLEAGUE} shares {book['name']!r} with {LIVE_USER} (Read and write)")


def add_card(dave, peer):
    """Dave adds `peer` to his address book: his server then files an invitation of `peer`."""
    if not cards_of(dave, peer):
        dave.create("ContactCard", {"name": {"full": peer}, "emails": {"e": {"address": peer}},
                                    "addressBookIds": {default_book(dave)["id"]: True}})
        say(f"server: {COLLEAGUE} adds {peer} to his address book")


def default_book(dave):
    books = dave.call("AddressBook/get", {"ids": None})["list"]
    return next((b for b in books if b.get("isDefault")), books[0])


def shared_display(alice_jmap, dave):
    """Return the name of dave's calendar in alice's source selector."""
    session = alice_jmap._session()
    account_name = session["accounts"][dave.account_id]["name"]
    return f"{account_name}: {default_calendar(dave)['name']}"


def shared_book_display(alice_jmap, dave):
    """Return the name of dave's address book in alice's source selector."""
    session = alice_jmap._session()
    account_name = session["accounts"][dave.account_id]["name"]
    return f"{account_name}: {default_book(dave)['name']}"


def event_item(summary):
    return find(evolution(), None, prefix=f"Calendar Event: Summary is {summary}", showing=True)


def menu_names():
    return [node.name for node in descendants(evolution(), "menu item")
            if is_showing(node) and node.name]


def answer_in_view(summary, item_name):
    """Pick `item_name` in the context menu of the meeting; return the names of the menu."""
    right_click(wait_for(lambda: event_item(summary), f"{summary!r} in the calendar view"))
    time.sleep(2)
    names = menu_names()
    say(f"context menu: {names}")
    screenshot("context-menu")
    entry = next((node for node in descendants(evolution(), "menu item")
                  if is_showing(node) and node.name.replace("_", "") == item_name), None)
    if entry is None:
        pyatspi.Registry.generateKeyboardEvent(ESCAPE_KEY, None, pyatspi.KEY_SYM)
        time.sleep(1)
        return names, False
    click_at(entry)
    say(f"clicked {item_name!r}")
    return names, True


def create_appointment(summary, display):
    """Make an appointment in the selected calendar `display` in the editor."""
    select_source(display)
    menu_item("File/New/Appointment")
    editor = wait_for(lambda: window("Appointment"), "the appointment editor")
    set_text(wait_for(lambda: labelled_field(editor, "Summary:"), "the Summary field"), summary)
    combo = wait_for(lambda: find(editor, "combo box", prefix="    "), "the calendar of the appointment")
    target = combo.name.strip()
    say(f"the appointment goes to {target!r}")
    screenshot("appointment-editor")
    click_button(editor, "Save and Close")
    wait_for(lambda: window("Appointment") is None, "the appointment editor closes")
    return target


def create_contact(full_name, display):
    """Make a contact of `full_name` in the selected address book `display`."""
    select_source(display)
    menu_item("File/New/Contact")
    editor = wait_for(lambda: window("Contact Editor"), "the contact editor")
    field = wait_for(lambda: next((node for node in descendants(editor, "text")
                                   if labelled_by_name(node) in ("Full Name...", "Full Name…")),
                                  None), "the Full Name field")
    set_text(field, full_name)
    screenshot("contact-editor")
    click_button(editor, "Save")
    wait_for(lambda: window("Contact Editor") is None, "the contact editor closes")


def alice():
    jmap = server()
    dave = colleague()
    peer = wait_peer("address")
    add_card(dave, peer)
    shared = Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True, account_id=dave.account_id)
    display = shared_display(jmap, dave)
    try:
        wait_for(lambda: source_cell(display), f"{display!r} in the source selector", timeout=120)
        say(f"alice's Evolution shows {display!r}")
        screenshot("shared-calendar")
        tell("shared", COLLEAGUE)
        if wanted("invite"):
            summary = wait_peer("invited", timeout=TRANSFER_SECONDS * 2)
            alice_invite(jmap, dave, shared, summary, display)
        if wanted("appointment"):
            alice_appointment(jmap, dave, display)
        if wanted("book"):
            alice_book(jmap, dave)
        expect_no_errors()
        expect_no_errors("dbus.log")
        if FAILURES:
            raise ScenarioFailure(f"failed cases: {FAILURES}")
    finally:
        tell("done")
        for title in (MEETING, APPOINTMENT):
            remove_event(dave, title)
            remove_event(jmap, title)
        share(dave, principal_of(jmap), None)
        share_book(dave, principal_of(jmap), None)
        for card in cards_of(dave, peer):
            dave.call("ContactCard/set", {"destroy": [card]})
        for card in cards_named(dave, CONTACT_NAME):
            dave.call("ContactCard/set", {"destroy": [card]})
        say("cleanup: dave removed the shares and the cards")


def refresh_source(display):
    """Refresh the calendar `display` with the item of its context menu."""
    right_click(wait_for(lambda: source_cell(display), f"{display!r} in the source selector"))
    entry = wait_for(lambda: next((node for node in descendants(evolution(), "menu item")
                                   if is_showing(node) and node.name.replace("_", "") == "Refresh"),
                                  None), "the Refresh item of the context menu")
    click_at(entry)
    say(f"clicked 'Refresh' of {display!r}")


def alice_invite(jmap, dave, shared, summary, display):
    try:
        copy = wait_for(lambda: (events_titled(dave, summary) or [None])[0],
                        "the meeting on the server of dave", timeout=TRANSFER_SECONDS)
    except ScenarioFailure as failure:
        failed("invite: filed at dave", str(failure))
        tell("answered")
        return
    say(f"server: dave has {len(events_titled(dave, summary))} copies, dave is "
        f"{status_of(copy, COLLEAGUE)!r}")
    seen = events_titled(shared, summary)
    say(f"server: alice reads {len(seen)} copies in dave's account")
    try:
        wait_for(lambda: event_item(summary), f"{summary!r} in alice's calendar view",
                 timeout=PUSH_SECONDS)
        say("alice's Evolution shows the meeting")
    except ScenarioFailure as failure:
        # Row T5 of the lab report: Stalwart pushes no change of a shared account.
        failed("invite: pushed to alice", str(failure))
        refresh_source(display)
        try:
            wait_for(lambda: event_item(summary), f"{summary!r} in alice's calendar view "
                     "after the refresh", timeout=60)
            say("alice's Evolution shows the meeting after the refresh")
        except ScenarioFailure as failure:
            failed("invite: shown at alice", str(failure))
            tell("answered")
            return
    screenshot("meeting-in-shared-calendar")
    own = events_titled(jmap, summary)
    if own:
        failed("invite: copies", f"alice's own calendar has {len(own)} copies")
    names, clicked = answer_in_view(summary, "Accept")
    if not clicked:
        # The account of dave names alice as its participant identity, so Evolution
        # sees alice as no attendee of the meeting. The RSVP items stay hidden.
        say(f"note: no Accept for dave in alice's context menu: {names}")
        if dave_status_changed(dave, summary):
            failed("invite: dave's answer", "dave's status changed with no answer")
        tell("answered", "none")
        wait_peer("answer-checked", timeout=TRANSFER_SECONDS * 2)
        return
    try:
        wait_for(lambda: status_of((events_titled(dave, summary) or [{}])[0], COLLEAGUE) == "accepted",
                 "dave accepted on the server of dave", timeout=90)
        event = events_titled(dave, summary)[0]
        say(f"server: dave's copy says {status_of(event, COLLEAGUE)!r}, participants "
            f"{event.get('participants')}")
    except ScenarioFailure as failure:
        events = events_titled(dave, summary)
        failed("invite: accept for dave", f"{failure}; dave has {len(events)} copies, "
               f"participants {[e.get('participants') for e in events]}")
    own = events_titled(jmap, summary)
    if own:
        failed("invite: copies after the answer", f"alice's own calendar has {len(own)} copies")
    tell("answered", "accepted")
    wait_peer("answer-checked", timeout=TRANSFER_SECONDS * 2)


def dave_status_changed(dave, summary):
    return status_of((events_titled(dave, summary) or [{}])[0], COLLEAGUE) != "needs-action"


def alice_appointment(jmap, dave, display):
    target = create_appointment(APPOINTMENT, display)
    if target != display:
        failed("appointment: calendar", f"the editor saves to {target!r}, not {display!r}")
    try:
        wait_for(lambda: len(events_titled(dave, APPOINTMENT)) == 1,
                 "the appointment on the server of dave", timeout=60)
        say("server: dave has one copy of the appointment")
    except ScenarioFailure as failure:
        failed("appointment: at dave", f"{failure}; dave has {len(events_titled(dave, APPOINTMENT))}")
    own = events_titled(jmap, APPOINTMENT)
    if own:
        failed("appointment: copies", f"alice's own calendar has {len(own)} copies")
    screenshot("appointment-done")


def alice_book(jmap, dave):
    display = shared_book_display(jmap, dave)
    menu_item("View/Window/Contacts")
    try:
        wait_for(lambda: source_cell(display), f"{display!r} in the source selector", timeout=120)
    except ScenarioFailure as failure:
        failed("book: shown at alice", str(failure))
        return
    say(f"alice's Evolution shows {display!r}")
    screenshot("shared-book")
    create_contact(CONTACT_NAME, display)
    try:
        wait_for(lambda: len(cards_named(dave, CONTACT_NAME)) == 1,
                 "the contact on the server of dave", timeout=60)
        say("server: dave has one copy of the contact")
    except ScenarioFailure as failure:
        failed("book: at dave", f"{failure}; dave has {len(cards_named(dave, CONTACT_NAME))}")
    own = cards_named(jmap, CONTACT_NAME)
    if own:
        failed("book: copies", f"alice's own address book has {len(own)} copies")
    screenshot("book-done")
    menu_item("View/Window/Calendar")


def bob():
    jmap = server()
    wait_peer("address")
    colleague_address = wait_peer("shared", timeout=300)
    calendar = calendar_name(jmap)
    select_source(calendar)
    try:
        if wanted("invite"):
            create_meeting(jmap, colleague_address, MEETING, calendar)
            tell("invited", MEETING)
            answer = wait_peer("answered", timeout=TRANSFER_SECONDS * 3)
            expected = "needs-action" if answer == "none" else answer
            try:
                wait_for(lambda: status_of((events_titled(jmap, MEETING) or [{}])[0],
                                           colleague_address) == expected,
                         f"{colleague_address} {expected} on the server of bob", timeout=TRANSFER_SECONDS)
                say(f"server: bob sees {colleague_address} {expected}")
            except ScenarioFailure as failure:
                event = (events_titled(jmap, MEETING) or [{}])[0]
                failed("invite: bob sees the answer", f"{failure}; participants {event.get('participants')}")
            tell("answer-checked")
        wait_peer("done", timeout=TRANSFER_SECONDS * 3)
        expect_no_errors()
        expect_no_errors("dbus.log")
        if FAILURES:
            raise ScenarioFailure(f"failed cases: {FAILURES}")
    finally:
        remove_event(jmap, MEETING)


def run():
    answer_passwords()
    tell("address", LIVE_USER)
    if INSTANCE == "alice":
        alice()
    else:
        bob()


main(setup_sharing, run, component="calendar", instances=("alice", "bob"))
