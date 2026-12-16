# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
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
    LIVE_USER,
    ScenarioFailure,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    labelled_field,
    main,
    menu_item,
    message_list,
    say,
    screenshot,
    select_folder,
    select_message,
    select_source,
    set_text,
    tell,
    wait_for,
    wait_peer,
    window,
)
from two_server import (
    ACCOUNT,
    TRANSFER_SECONDS,
    answer_passwords,
    banner,
    calendar_name,
    create_meeting,
    expect_editor_status,
    one_event,
    pick_calendar,
    remove_event,
    server,
    setup,
    status_of,
)

TAG = str(int(time.time()))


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
    create_meeting(jmap, peer, summary, calendar)
    invited_at = time.time()
    tell("invite-sent", summary)

    wait_peer("accepted", timeout=TRANSFER_SECONDS * 2)
    wait_for(lambda: status_of(one_event(jmap, summary), peer) == "accepted",
             f"{peer} accepted on the server of alice", timeout=TRANSFER_SECONDS)
    say(f"server: {peer} accepted, {time.time() - invited_at:.1f} s after the invitation")
    expect_editor_status(summary, peer, "Accepted")
    say(f"the editor shows {peer} as Accepted, {time.time() - invited_at:.1f} s after the invitation")
    expect_no_errors()
    expect_no_errors("dbus.log")
    remove_event(jmap, summary)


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


def run():
    answer_passwords()
    tell("address", LIVE_USER)
    if INSTANCE == "alice":
        alice()
    else:
        bob()


main(setup, run, component={"alice": "calendar", "bob": "mail"}, instances=("alice", "bob"))
