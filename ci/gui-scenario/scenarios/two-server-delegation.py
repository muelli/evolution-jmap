# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a delegate answers an invitation in Evolution on the two-server lab.

Alice (GUI_SCENARIO_JMAP_URL) and a colleague on her server
(GUI_SCENARIO_COLLEAGUE_USER, "dave") use the same server. Bob
(GUI_SCENARIO_JMAP_URL_2) is on the other server. Before Evolution starts,
dave makes alice his delegate: he shares his default calendar and his Inbox
with her (the Editor levels of the Sharing page). He adds bob to his address
book, so that his server files an invitation of bob in his calendar.

1. Bob invites dave to a meeting in his Evolution. Dave's server has the
   invitation in his Inbox and one copy in his calendar.
2. Alice refreshes dave's calendar (Stalwart pushes no change of a shared
   account), opens dave's Inbox under "Shared" in her Evolution, selects the
   invitation and clicks Accept. The invitation must find the copy in dave's
   calendar. The transcript names the text of the invitation and of the note
   after the click.
3. Dave's server must show dave as accepted, with alice as `sentBy`
   (RFC 5546 3.2.3, RFC 8984 4.4.6), and no participant for alice. Dave's
   calendar has one copy, alice's own calendar none.
4. Bob's server must get one answer for dave, with SENT-BY alice on the
   ATTENDEE line of the REPLY, and must show dave as accepted.

With GUI_SCENARIO_CASES=no-alias, alice's identity has no alias for dave.
Else it has dave's address as an alias, as Evolution needs to find the
attendee a delegate answers for.

At the end, dave removes the shares, the card and the events.
"""

import json
import os
import re
import time

from scenario import (
    INSTANCE,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    is_showing,
    main,
    menu_item,
    click_at,
    right_click,
    source_cell,
    message_list,
    say,
    screenshot,
    select_message,
    select_source,
    tell,
    text_of,
    wait_for,
    wait_peer,
)
from two_server import (
    TRANSFER_SECONDS,
    answer_passwords,
    calendar_name,
    create_meeting,
    events_titled,
    owner_heading,
    remove_event,
    select_shared,
    server,
    setup,
    status_of,
)

TAG = str(int(time.time()))
MEETING = f"Meeting for a delegate {TAG}"
COLLEAGUE = os.environ.get("GUI_SCENARIO_COLLEAGUE_USER", "")
COLLEAGUE_PASSWORD = os.environ.get("GUI_SCENARIO_COLLEAGUE_PASSWORD", "")
PRINCIPALS = "urn:ietf:params:jmap:principals"
OWNER = "urn:ietf:params:jmap:principals:owner"
# The rights of the Editor levels of the jmap-ui Sharing page.
CAL_EDITOR = {"mayReadFreeBusy": True, "mayReadItems": True, "mayWriteOwn": True,
              "mayRSVP": True, "mayWriteAll": True, "mayUpdatePrivate": True}
MAIL_EDITOR = {"mayReadItems": True, "mayAddItems": True, "maySetSeen": True,
               "maySetKeywords": True, "mayRemoveItems": True}
# GUI_SCENARIO_CASES=no-alias: the identity of alice has no alias for dave.
ALIAS = "no-alias" not in os.environ.get("GUI_SCENARIO_CASES", "").split(",")
FAILURES = []


def failed(case, detail):
    FAILURES.append(case)
    say(f"FAIL: {case}: {detail}")


def passed(case, detail):
    say(f"PASS: {case}: {detail}")


def colleague():
    if not COLLEAGUE:
        raise ScenarioFailure("this scenario needs GUI_SCENARIO_COLLEAGUE_USER")
    return Jmap(user=COLLEAGUE, password=COLLEAGUE_PASSWORD, rebase=True)


def principal_of(jmap):
    session = jmap._session()
    return session["accounts"][jmap.account_id]["accountCapabilities"][OWNER]["principalId"]


def default_calendar(dave):
    calendars = dave.call("Calendar/get", {"ids": None})["list"]
    return next((c for c in calendars if c.get("isDefault")), calendars[0])


def share(dave, alice_principal, calendar_rights, mail_rights):
    calendar = default_calendar(dave)
    result = dave.call("Calendar/set", {"update": {
        calendar["id"]: {f"shareWith/{alice_principal}": calendar_rights}}}, extra_using=(PRINCIPALS,))
    if result.get("notUpdated"):
        raise ScenarioFailure(f"dave could not share his calendar: {result['notUpdated']}")
    result = dave.call("Mailbox/set", {"update": {
        dave.mailbox_id("inbox"): {f"shareWith/{alice_principal}": mail_rights}}},
        extra_using=(PRINCIPALS,))
    if result.get("notUpdated"):
        raise ScenarioFailure(f"dave could not share his Inbox: {result['notUpdated']}")
    return calendar


def cards_of(dave, address):
    ids = dave.call("ContactCard/query", {})["ids"]
    if not ids:
        return []
    cards = dave.call("ContactCard/get", {"ids": ids})["list"]
    return [card["id"] for card in cards
            if any(e.get("address") == address for e in (card.get("emails") or {}).values())]


def default_book(dave):
    books = dave.call("AddressBook/get", {"ids": None})["list"]
    return next((b for b in books if b.get("isDefault")), books[0])["id"]


def setup_delegation():
    if INSTANCE != "alice":
        setup()
        return
    # Evolution finds the user's attendee by the addresses of the identities.
    setup(aliases=(COLLEAGUE,) if ALIAS else ())
    say(f"setup: the identity of alice has the alias {COLLEAGUE!r}" if ALIAS else
        "setup: the identity of alice has no alias")
    dave = colleague()
    calendar = share(dave, principal_of(server()), CAL_EDITOR, MAIL_EDITOR)
    say(f"setup: {COLLEAGUE} shares {calendar['name']!r} and his Inbox with {LIVE_USER} (Editor)")


def participants(event):
    """Return a short list of (address, status, sentBy) of `event`."""
    found = []
    for participant in (event.get("participants") or {}).values():
        address = participant.get("email") or participant.get("calendarAddress") or ""
        found.append((address.removeprefix("mailto:"), participant.get("participationStatus"),
                      participant.get("sentBy")))
    return found


def sent_by_of(event, address):
    for participant in (event.get("participants") or {}).values():
        email = participant.get("email") or participant.get("calendarAddress") or ""
        if email.removeprefix("mailto:").lower() == address.lower():
            return participant.get("sentBy")
    return None


# Alice, the delegate.


def invitation_cells(summary):
    return [cell for cell in descendants(message_list(), "table cell") if summary in (cell.name or "")]


def wait_invitation(summary):
    """Wait until the message list shows a mail about `summary`; refresh while waiting.

    Stalwart pushes no change of a shared account (row T6 of the lab report).
    """
    deadline = time.monotonic() + TRANSFER_SECONDS
    while not invitation_cells(summary):
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"timed out after {TRANSFER_SECONDS}s: the invitation in dave's Inbox")
        menu_item("Folder/Refresh")
        time.sleep(10)
    return invitation_cells(summary)[0]


def invitation_texts():
    """Return the showing texts of the invitation view."""
    texts = []
    for node in descendants(evolution(), "section"):
        try:
            text = text_of(node).strip()
        except Exception:  # noqa: BLE001
            continue
        if text and is_showing(node) and len(text) < 300:
            texts.append(text)
    return texts


def shared_display(alice_jmap, dave):
    """Return the name of dave's calendar in alice's source selector."""
    account_name = alice_jmap._session()["accounts"][dave.account_id]["name"]
    return f"{account_name}: {default_calendar(dave)['name']}"


def event_item(summary):
    return find(evolution(), None, prefix=f"Calendar Event: Summary is {summary}", showing=True)


def refresh_calendar(display, summary):
    """Refresh dave's calendar in the calendar view until it shows `summary`.

    Stalwart pushes no change of a shared account (row T6 of the lab report).
    Without the meeting in dave's calendar, the invitation offers alice's own.
    """
    menu_item("View/Window/Calendar")
    select_source(display)
    right_click(wait_for(lambda: source_cell(display), f"{display!r} in the source selector"))
    entry = wait_for(lambda: next((node for node in descendants(evolution(), "menu item")
                                   if is_showing(node) and node.name.replace("_", "") == "Refresh"),
                                  None), "the Refresh item of the context menu")
    click_at(entry)
    say(f"clicked 'Refresh' of {display!r}")
    wait_for(lambda: event_item(summary), f"{summary!r} in dave's calendar at alice", timeout=60)
    say("alice's calendar view shows the meeting in dave's calendar")
    menu_item("View/Window/Mail")
    time.sleep(3)


def alice():
    jmap = server()
    dave = colleague()
    peer = wait_peer("address")
    if not cards_of(dave, peer):
        dave.create("ContactCard", {"name": {"full": peer}, "emails": {"e": {"address": peer}},
                                    "addressBookIds": {default_book(dave): True}})
        say(f"server: {COLLEAGUE} adds {peer} to his address book")
    heading = owner_heading(jmap, dave)
    try:
        select_shared(heading, "Inbox")
        tell("shared", COLLEAGUE)
        summary = wait_peer("invited", timeout=TRANSFER_SECONDS * 2)
        answered = alice_answers(jmap, dave, summary, heading)
        tell("answered", "accepted" if answered else "none")
        wait_peer("answer-checked", timeout=TRANSFER_SECONDS * 2)
        expect_no_errors()
        expect_no_errors("dbus.log")
        if FAILURES:
            raise ScenarioFailure(f"failed cases: {FAILURES}")
    finally:
        tell("done")
        remove_event(dave, MEETING)
        remove_event(jmap, MEETING)
        share(dave, principal_of(jmap), None, None)
        for card in cards_of(dave, peer):
            dave.call("ContactCard/set", {"destroy": [card]})
        say("cleanup: dave removed the shares and the card")


def alice_answers(jmap, dave, summary, heading):
    try:
        copy = wait_for(lambda: (events_titled(dave, summary) or [None])[0],
                        "the meeting on the server of dave", timeout=TRANSFER_SECONDS)
        say(f"server: dave has {len(events_titled(dave, summary))} copies, participants "
            f"{participants(copy)}")
    except ScenarioFailure as failure:
        failed("filed at dave", str(failure))
        return False
    try:
        refresh_calendar(shared_display(jmap, dave), summary)
        cell = wait_invitation(summary)
    except ScenarioFailure as failure:
        failed("invitation in dave's Inbox at alice", str(failure))
        return False
    select_message(cell.name)
    accept = wait_for(lambda: find(evolution(), None, "Accept", showing=True), "the Accept button")
    time.sleep(2)
    say(f"the invitation shows: {invitation_texts()}")
    screenshot("invitation-at-delegate")
    do_action(accept)
    say("clicked 'Accept'")
    time.sleep(10)
    say(f"the invitation shows after the click: {invitation_texts()}")
    screenshot("invitation-answered")
    check_dave(jmap, dave, summary)
    return True


def check_dave(jmap, dave, summary):
    def changed():
        events = events_titled(dave, summary)
        if len(events) != 1:
            return events or None
        mine = status_of(events[0], COLLEAGUE)
        if mine != "needs-action" or status_of(events[0], LIVE_USER) is not None:
            return events
        return None

    try:
        events = wait_for(changed, "an answer on the server of dave", timeout=90)
    except ScenarioFailure as failure:
        events = events_titled(dave, summary)
        failed("answer at dave", f"{failure}; participants {[participants(e) for e in events]}")
        return
    say(f"server: dave has {len(events)} copies, participants {[participants(e) for e in events]}")
    if len(events) != 1:
        failed("one copy at dave", f"{len(events)} copies")
        return
    event = events[0]
    status = status_of(event, COLLEAGUE)
    if status == "accepted":
        passed("dave accepted", "at dave")
    else:
        failed("dave accepted", f"dave is {status!r}")
    extra = status_of(event, LIVE_USER)
    if extra is None:
        passed("no participant for the delegate", "at dave")
    else:
        failed("no participant for the delegate", f"{LIVE_USER} is a participant, {extra!r}")
    sent_by = sent_by_of(event, COLLEAGUE)
    if (sent_by or "").removeprefix("mailto:").lower() == LIVE_USER.lower():
        passed("sentBy is the delegate", f"sentBy {sent_by!r}")
    else:
        failed("sentBy is the delegate", f"sentBy {sent_by!r}")
    own = events_titled(jmap, summary)
    if own:
        failed("no copy at the delegate", f"alice's own calendar has {len(own)} copies, "
               f"participants {[participants(e) for e in own]}")
    else:
        passed("no copy at the delegate", "alice's own calendar has none")


# Bob, the organizer.


def replies(jmap, summary):
    """Return the iTIP REPLY parts of the mails about `summary` in bob's Inbox."""
    box = jmap.mailbox_id("inbox")
    ids = jmap.call("Email/query", {"filter": {"inMailbox": box, "text": summary}})["ids"]
    if not ids:
        return []
    found = []
    for email in jmap.call("Email/get", {"ids": ids, "properties": ["subject", "blobId", "from"]})["list"]:
        raw = jmap.download(email["blobId"]).decode("utf-8", "replace")
        if "METHOD:REPLY" not in raw.replace("\r\n ", ""):
            continue
        unfolded = raw.replace("\r\n ", "").replace("\n ", "")
        attendees = re.findall(r"^ATTENDEE[^\r\n]*", unfolded, re.MULTILINE)
        found.append({"subject": email["subject"], "from": email.get("from"), "attendees": attendees})
    return found


def bob():
    jmap = server()
    wait_peer("address")
    colleague_address = wait_peer("shared", timeout=300)
    calendar = calendar_name(jmap)
    select_source(calendar)
    try:
        create_meeting(jmap, colleague_address, MEETING, calendar)
        tell("invited", MEETING)
        answer = wait_peer("answered", timeout=TRANSFER_SECONDS * 3)
        if answer == "accepted":
            bob_checks(jmap, colleague_address)
        tell("answer-checked")
        wait_peer("done", timeout=TRANSFER_SECONDS * 3)
        expect_no_errors()
        expect_no_errors("dbus.log")
        if FAILURES:
            raise ScenarioFailure(f"failed cases: {FAILURES}")
    finally:
        remove_event(jmap, MEETING)


def bob_checks(jmap, colleague_address):
    try:
        found = wait_for(lambda: replies(jmap, MEETING) or None, "a REPLY in bob's Inbox", timeout=TRANSFER_SECONDS)
    except ScenarioFailure as failure:
        failed("REPLY at bob", str(failure))
        found = []
    time.sleep(10)
    found = replies(jmap, MEETING) or found
    say(f"server: bob has {len(found)} REPLY mails: {json.dumps(found)}")
    if len(found) > 1:
        failed("one REPLY at bob", f"{len(found)} REPLY mails")
    for reply in found[:1]:
        lines = reply["attendees"]
        dave_lines = [line for line in lines if colleague_address.lower() in line.lower()]
        if dave_lines and "PARTSTAT=ACCEPTED" in dave_lines[0]:
            passed("REPLY for dave", dave_lines[0])
        else:
            failed("REPLY for dave", f"ATTENDEE lines {lines}")
        if dave_lines and re.search(r"SENT-BY=\"?mailto:", dave_lines[0], re.IGNORECASE):
            passed("REPLY has SENT-BY", dave_lines[0])
        else:
            failed("REPLY has SENT-BY", f"ATTENDEE lines {lines}")
    event = (events_titled(jmap, MEETING) or [{}])[0]
    say(f"server: bob's copy has participants {participants(event)}")
    status = status_of(event, colleague_address)
    if status == "accepted":
        passed("bob sees dave accepted", "at bob")
    else:
        failed("bob sees dave accepted", f"dave is {status!r} at bob")


def run():
    answer_passwords()
    tell("address", LIVE_USER)
    if INSTANCE == "alice":
        alice()
    else:
        bob()


main(setup_delegation, run, component={"alice": "mail", "bob": "calendar"}, instances=("alice", "bob"))
