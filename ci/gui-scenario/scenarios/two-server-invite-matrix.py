# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: the invite matrix of the two-server lab, done by two Evolutions.

Alice (GUI_SCENARIO_JMAP_URL) organizes, bob (GUI_SCENARIO_JMAP_URL_2) is the
attendee on the other server. The servers send the iMIP mails over SMTP
(docs/two-server-lab.md). Each case is a user action in Evolution and
checks of both servers:

- answers: alice makes three meetings. Bob answers them in the invitation
  with Accept, Tentative and Decline. Alice's server and alice's editor
  show each answer, and bob's server has one copy of each meeting.
- time-change: alice moves the accepted meeting one hour later and sends
  the update. Bob's server has the new start, and bob's message list shows
  the update.
- cancel: alice deletes the tentative meeting and sends the cancellation.
  Bob gets it, and bob's server has no live copy after bob removes it.
- cancel-declined: alice deletes the declined meeting. The transcript
  tells if bob gets a cancellation (row T3 of the lab report: Stalwart
  sends none to a declined attendee).

GUI_SCENARIO_CASES=answers,cancel runs only these cases. The later cases
need the meetings of "answers".
"""

import time

from scenario import (
    INSTANCE,
    LIVE_USER,
    ScenarioFailure,
    click_at,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    is_showing,
    main,
    message_list,
    pyatspi,
    right_click,
    say,
    screenshot,
    select_folder,
    select_message,
    select_source,
    set_text,
    tell,
    text_of,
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
    events_titled,
    expect_editor_status,
    one_event,
    open_meeting,
    pick_calendar,
    remove_event,
    server,
    setup,
    status_of,
    wanted,
)

TAG = str(int(time.time()))
ANSWERS = {"accept": ("Accept", "accepted", "Accepted"),
           "tentative": ("Tentative", "tentative", "Tentative"),
           "decline": ("Decline", "declined", "Declined")}
TAB_KEY = 0xFF09
# A failed check of a case: the scenario goes on with the next case and fails at the end.
FAILURES = []


def failed(case, detail):
    FAILURES.append(case)
    say(f"FAIL: {case}: {detail}")


def expect_no_failures():
    if FAILURES:
        raise ScenarioFailure(f"failed cases: {FAILURES}")


def summary_of(answer):
    return f"Meeting {answer} {TAG}"


def alert_buttons():
    """Return {name: button} of the showing alerts and dialogs of Evolution."""
    found = {}
    for role in ("alert", "dialog"):
        for node in descendants(evolution(), role, max_depth=3):
            if is_showing(node):
                for button in descendants(node, "button"):
                    found[button.name] = button
    return found


# Alice.


def alice_answers(jmap, peer, calendar):
    for answer in ANSWERS:
        create_meeting(jmap, peer, summary_of(answer), calendar)
    tell("invites-sent")
    wait_peer("answered", timeout=TRANSFER_SECONDS * 3)
    for answer, (_, status, shown) in ANSWERS.items():
        summary = summary_of(answer)
        try:
            wait_for(lambda: status_of(one_event(jmap, summary), peer) == status,
                     f"{peer} {status} on the server of alice", timeout=90)
        except ScenarioFailure as failure:
            failed(f"answers: {answer}", f"{failure}; the server of alice has "
                   f"{status_of(one_event(jmap, summary), peer)!r}")
            continue
        say(f"server: {summary!r}: {peer} is {status}")
        expect_editor_status(summary, peer, shown)


def start_time_field(editor, start):
    """Return the showing time entry whose text is the time of `start` (local "...T13:30:00")."""
    clock = time.strptime(start[11:16], "%H:%M")
    forms = {time.strftime("%H:%M", clock), time.strftime("%I:%M %p", clock).lstrip("0")}
    fields = [node for node in descendants(editor, "text") if is_showing(node)
              and ":" in (text_of(node) or "") and len(text_of(node).strip()) <= 8]
    say(f"time fields of the editor: {[text_of(node) for node in fields]}")
    for node in fields:
        if text_of(node).strip() in forms:
            return node
    raise ScenarioFailure(f"no time field of the editor shows {sorted(forms)}")


def maybe_alert(button, seconds):
    """Click `button` if an alert with it shows within `seconds`; return True if it did."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        found = alert_buttons().get(button)
        if found is not None:
            click_at(found)
            say(f"clicked {button!r} in the alert")
            return True
        time.sleep(0.5)
    return False


def alice_time_change(jmap, peer):
    summary = summary_of("accept")
    before = one_event(jmap, summary)
    title = open_meeting(summary)
    editor = window(title)
    field = start_time_field(editor, before["start"])
    old = text_of(field).strip()
    twelve_hour = old.endswith(("AM", "PM"))
    form = "%I:%M %p" if twelve_hour else "%H:%M"
    moved = time.localtime(time.mktime(time.strptime(f"2026-01-01 {old}", f"%Y-%m-%d {form}")) + 3600)
    new = time.strftime(form, moved).lstrip("0") if twelve_hour else time.strftime(form, moved)
    set_text(field, new)
    pyatspi.Registry.generateKeyboardEvent(TAB_KEY, None, pyatspi.KEY_SYM)
    say(f"start time {old!r} to {new!r}")
    screenshot("time-change-editor")
    # The handler can ask about the update in a dialog: a real click, not an action call.
    click_at(wait_for(lambda: find(editor, "button", "Save and Close"), "Save and Close"))
    if not maybe_alert("Send", 10):
        say("Evolution asked nothing about the update")
    wait_for(lambda: window(title) is None, "the meeting editor closes")
    after = wait_for(lambda: (lambda e: e if e["start"] != before["start"] else None)(
        one_event(jmap, summary)), "the new start on the server of alice")
    say(f"server: start {before['start']} to {after['start']}, sequence {after.get('sequence')}")
    tell("time-changed", after["start"])
    wait_peer("time-change-checked", timeout=TRANSFER_SECONDS * 2)


def delete_meeting(summary):
    """Select the meeting in the calendar view and delete it with a notice."""
    item = wait_for(lambda: find(evolution(), None, prefix=f"Calendar Event: Summary is {summary}",
                                 showing=True), f"{summary!r} in the calendar view")
    right_click(item)
    entry = wait_for(lambda: find(evolution(), "menu item", prefix="Delete", showing=True),
                     "the Delete item of the context menu")
    say(f"context menu: {entry.name!r}")
    click_at(entry)
    for _ in range(2):
        end = time.monotonic() + 10
        while time.monotonic() < end and not alert_buttons():
            time.sleep(0.5)
        buttons = alert_buttons()
        if not buttons:
            break
        say(f"the alert offers {sorted(buttons)}")
        name = next((n for n in ("Delete and Send Notice", "Send Notice", "Send", "Delete")
                     if n in buttons), None)
        if name is None:
            raise ScenarioFailure(f"the alert offers {sorted(buttons)}")
        click_at(buttons[name])
        say(f"clicked {name!r} in the alert")
        time.sleep(1)
    wait_for(lambda: find(evolution(), None, prefix=f"Calendar Event: Summary is {summary}",
                          showing=True) is None, f"{summary!r} leaves the calendar view")
    say(f"deleted {summary!r}")


def alice_cancel(jmap, answer):
    summary = summary_of(answer)
    delete_meeting(summary)
    wait_for(lambda: not events_titled(jmap, summary), "the meeting leaves the server of alice")
    tell(f"cancelled-{answer}", summary)
    wait_peer(f"cancel-{answer}-checked", timeout=TRANSFER_SECONDS * 2)


def alice():
    jmap = server()
    peer = wait_peer("address")
    calendar = calendar_name(jmap)
    select_source(calendar)
    try:
        if wanted("answers"):
            alice_answers(jmap, peer, calendar)
        if wanted("time-change"):
            alice_time_change(jmap, peer)
        if wanted("cancel"):
            alice_cancel(jmap, "tentative")
        if wanted("cancel-declined"):
            alice_cancel(jmap, "decline")
        expect_no_errors()
        expect_no_errors("dbus.log")
        expect_no_failures()
    finally:
        for answer in ANSWERS:
            remove_event(jmap, summary_of(answer))


# Bob.


def invitation_cells(summary):
    return [cell for cell in descendants(message_list(), "table cell")
            if summary in (cell.name or "")]


# Bob's mails about each meeting after his answer. A cancellation can arrive
# before alice reports it.
ANSWERED_CELLS = {}


def bob_answers(jmap, calendar):
    wait_peer("invites-sent", timeout=TRANSFER_SECONDS * 3)
    select_folder(ACCOUNT, "Inbox")
    for answer, (button, status, _) in ANSWERS.items():
        summary = summary_of(answer)
        cell = wait_for(lambda: (invitation_cells(summary) or [None])[0],
                        f"the invitation of {summary!r}", timeout=TRANSFER_SECONDS)
        select_message(cell.name)
        node = wait_for(lambda: find(evolution(), None, button, showing=True),
                        f"the {button} button")
        pick_calendar(calendar)
        do_action(node)
        say(f"clicked {button!r}")
        note = wait_for(lambda: banner("Sent"), "the note of the invitation")
        say(f"the invitation says {note!r}")
        screenshot(f"answer-{answer}")
        events = events_titled(jmap, summary)
        say(f"server: bob has {len(events)} copies of {summary!r}, "
            f"status {[status_of(e, LIVE_USER) for e in events]}")
        if answer != "decline":
            wait_for(lambda: status_of(one_event(jmap, summary), LIVE_USER) == status,
                     f"bob {status} on the server of bob")
        elif len(events) > 1:
            raise ScenarioFailure(f"bob has {len(events)} copies of {summary!r}")
        ANSWERED_CELLS[summary] = len(invitation_cells(summary))
    tell("answered")


def bob_time_change(jmap):
    start = wait_peer("time-changed", timeout=TRANSFER_SECONDS * 2)
    summary = summary_of("accept")
    wait_for(lambda: one_event(jmap, summary)["start"] == start,
             f"the new start {start} on the server of bob", timeout=TRANSFER_SECONDS)
    event = one_event(jmap, summary)
    say(f"server: bob's copy starts {event['start']}, sequence {event.get('sequence')}, "
        f"bob is {status_of(event, LIVE_USER)}")
    wait_for(lambda: len(invitation_cells(summary)) >= 2, "the update in bob's Inbox",
             timeout=TRANSFER_SECONDS)
    cells = invitation_cells(summary)
    say(f"bob's message list shows {[cell.name for cell in cells]}")
    select_message(cells[-1].name)
    time.sleep(3)
    screenshot("time-change-received")
    tell("time-change-checked")


def bob_cancel(jmap, answer):
    summary = wait_peer(f"cancelled-{answer}", timeout=TRANSFER_SECONDS * 2)
    before = ANSWERED_CELLS.get(summary, len(invitation_cells(summary)))
    try:
        wait_for(lambda: len(invitation_cells(summary)) > before, "the cancellation in bob's Inbox",
                 timeout=90)
    except ScenarioFailure:
        events = events_titled(jmap, summary)
        failed(f"cancel: {answer}", f"no cancellation of {summary!r} at bob after 90 s; "
               f"bob's server keeps {len(events)} copies, status "
               f"{[e.get('status') for e in events]}")
        tell(f"cancel-{answer}-checked")
        return
    cells = invitation_cells(summary)
    say(f"bob's message list shows {[cell.name for cell in cells]}")
    select_message(cells[-1].name)
    note = wait_for(lambda: banner(""), "the text of the cancellation")
    say(f"the cancellation says {note[:200]!r}")
    screenshot(f"cancel-{answer}-received")
    remove = find(evolution(), None, "Remove", showing=True)
    if remove is not None:
        do_action(remove)
        say("clicked 'Remove'")
    wait_for(lambda: all(e.get("status") == "cancelled" for e in events_titled(jmap, summary)),
             "no live copy on the server of bob", timeout=TRANSFER_SECONDS)
    say(f"server: bob has {len(events_titled(jmap, summary))} copies, none live")
    tell(f"cancel-{answer}-checked")


def bob():
    jmap = server()
    wait_peer("address")
    calendar = calendar_name(jmap)
    try:
        if wanted("answers"):
            bob_answers(jmap, calendar)
        if wanted("time-change"):
            bob_time_change(jmap)
        if wanted("cancel"):
            bob_cancel(jmap, "tentative")
        if wanted("cancel-declined"):
            bob_cancel(jmap, "decline")
        expect_no_errors()
        expect_no_errors("dbus.log")
        expect_no_failures()
    finally:
        for answer in ANSWERS:
            remove_event(jmap, summary_of(answer))


def run():
    answer_passwords()
    tell("address", LIVE_USER)
    if INSTANCE == "alice":
        alice()
    else:
        bob()


main(setup, run, component={"alice": "calendar", "bob": "mail"}, instances=("alice", "bob"))
