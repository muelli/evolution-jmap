# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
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

- recurring: alice makes a meeting that repeats daily three times, and
  bob accepts the series. Alice moves the second occurrence one hour later
  ("This Instance Only") and deletes the third with a notice. Bob's server
  has one copy, with the moved start and the excluded occurrence.
- same-server: alice invites bob and a colleague on her own server
  (GUI_SCENARIO_COLLEAGUE_USER) to one meeting. Bob accepts in Evolution,
  the colleague over JMAP. Alice's server and editor show both answers,
  and each side has one copy.

GUI_SCENARIO_CASES=answers,cancel runs only these cases. The cases from
"time-change" to "cancel-declined" need the meetings of "answers".
"""

import datetime
import os
import time

from scenario import (
    INSTANCE,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    click_at,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    is_showing,
    main,
    menu_item,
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
RECURRING = f"Daily meeting {TAG}"
SAME_SERVER = f"Meeting with a colleague {TAG}"
COLLEAGUE = os.environ.get("GUI_SCENARIO_COLLEAGUE_USER", "")
COLLEAGUE_PASSWORD = os.environ.get("GUI_SCENARIO_COLLEAGUE_PASSWORD", "")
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
        try:
            expect_editor_status(summary, peer, shown)
        except ScenarioFailure as failure:
            participants = one_event(jmap, summary).get("participants")
            failed(f"answers: {answer} in the editor", f"{failure}; server participants {participants}")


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


def move_start(summary, start, recurring=False):
    """Move the meeting `summary` that starts at `start` one hour later in its editor."""
    title = open_meeting(summary)
    editor = window(title)
    field = start_time_field(editor, start)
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
    # The question about a recurring meeting has "This Instance Only" on.
    if recurring and not maybe_alert("OK", 10):
        raise ScenarioFailure("Evolution did not ask which occurrences to change")
    if not maybe_alert("Send", 10):
        say("Evolution asked nothing about the update")
    wait_for(lambda: window(title) is None, "the meeting editor closes")


def alice_time_change(jmap, peer):
    summary = summary_of("accept")
    before = one_event(jmap, summary)
    move_start(summary, before["start"])
    after = wait_for(lambda: (lambda e: e if e["start"] != before["start"] else None)(
        one_event(jmap, summary)), "the new start on the server of alice")
    say(f"server: start {before['start']} to {after['start']}, sequence {after.get('sequence')}")
    tell("time-changed", after["start"])
    wait_peer("time-change-checked", timeout=TRANSFER_SECONDS * 2)


def delete_meeting(summary, entry_name="Delete"):
    """Select the meeting in the calendar view and delete it with a notice.

    `entry_name` is the start of the item of the context menu.
    """
    item = wait_for(lambda: find(evolution(), None, prefix=f"Calendar Event: Summary is {summary}",
                                 showing=True), f"{summary!r} in the calendar view")
    right_click(item)
    entry = wait_for(lambda: find(evolution(), "menu item", prefix=entry_name, showing=True),
                     f"the {entry_name!r} item of the context menu")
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


def day_later(start, days):
    """Return the local date-time `days` days after `start` ("2026-12-08T09:00:00")."""
    moment = datetime.datetime.fromisoformat(start[:19]) + datetime.timedelta(days=days)
    return moment.isoformat()


def rule_of(event):
    # Cyrus 3.13 names the rule "recurrenceRule", from an older draft.
    return event.get("recurrenceRules") or event.get("recurrenceRule")


def override(jmap, title, key):
    """Return the recurrence override `key` of the one event `title`, or None."""
    return (one_event(jmap, title).get("recurrenceOverrides") or {}).get(key)


def next_day():
    menu_item("View/Next")
    # The view of the day before can still show for a moment.
    time.sleep(3)


def alice_recurring(jmap, peer, calendar):
    event = create_meeting(jmap, peer, RECURRING, calendar, occurrences=3)
    event = wait_for(lambda: (lambda e: e if rule_of(e) else None)(one_event(jmap, RECURRING)),
                     "the rule of the meeting on the server of alice")
    say(f"server: the rule of {RECURRING!r} is {rule_of(event)}")
    tell("recurring-sent")
    wait_peer("recurring-answered", timeout=TRANSFER_SECONDS * 2)
    try:
        wait_for(lambda: status_of(one_event(jmap, RECURRING), peer) == "accepted",
                 f"{peer} accepted the series on the server of alice", timeout=90)
    except ScenarioFailure as failure:
        failed("recurring: accept", str(failure))
    moved = day_later(event["start"], 1)
    next_day()
    move_start(RECURRING, event["start"], recurring=True)
    try:
        change = wait_for(lambda: (lambda o: o if o and o.get("start") not in (None, moved) else None)(
            override(jmap, RECURRING, moved)), f"the moved occurrence {moved} on the server of alice")
    except ScenarioFailure as failure:
        failed("recurring: move one occurrence", f"{failure}; overrides "
               f"{one_event(jmap, RECURRING).get('recurrenceOverrides')}")
        change = {"start": ""}
    say(f"server: occurrence {moved} moved to {change['start']}")
    tell("instance-moved", f"{moved}|{change['start']}")
    wait_peer("instance-moved-checked", timeout=TRANSFER_SECONDS * 2)
    cancelled = day_later(event["start"], 2)
    next_day()
    delete_meeting(RECURRING, "Delete This Occurrence")
    try:
        wait_for(lambda: (override(jmap, RECURRING, cancelled) or {}).get("excluded"),
                 f"the excluded occurrence {cancelled} on the server of alice")
    except ScenarioFailure as failure:
        failed("recurring: cancel one occurrence", f"{failure}; overrides "
               f"{one_event(jmap, RECURRING).get('recurrenceOverrides')}")
    say(f"server: occurrence {cancelled} is excluded")
    tell("instance-cancelled", cancelled)
    wait_peer("instance-cancelled-checked", timeout=TRANSFER_SECONDS * 2)
    menu_item("View/Select Today")
    screenshot("recurring-done")


def participant_key(event, address):
    for key, participant in (event.get("participants") or {}).items():
        email = participant.get("email") or participant.get("calendarAddress") or ""
        if email.removeprefix("mailto:").lower() == address.lower():
            return key
    raise ScenarioFailure(f"{address} is not a participant of {event.get('title')!r}")


def alice_same_server(jmap, peer, calendar):
    if not COLLEAGUE:
        tell("same-server-sent")
        failed("same-server", "no GUI_SCENARIO_COLLEAGUE_USER")
        return
    colleague = Jmap(user=COLLEAGUE, password=COLLEAGUE_PASSWORD, rebase=True)
    try:
        create_meeting(jmap, [peer, COLLEAGUE], SAME_SERVER, calendar)
        tell("same-server-sent", SAME_SERVER)
        copy = wait_for(lambda: (events_titled(colleague, SAME_SERVER) or [None])[0],
                        f"the meeting on the server of {COLLEAGUE}", timeout=TRANSFER_SECONDS)
        key = participant_key(copy, COLLEAGUE)
        colleague.call("CalendarEvent/set", {
            "update": {copy["id"]: {f"participants/{key}/participationStatus": "accepted"}},
            "sendSchedulingMessages": True})
        say(f"server: {COLLEAGUE} accepted over JMAP")
        wait_peer("same-server-answered", timeout=TRANSFER_SECONDS * 2)
        for address in (peer, COLLEAGUE):
            try:
                wait_for(lambda: status_of(one_event(jmap, SAME_SERVER), address) == "accepted",
                         f"{address} accepted on the server of alice", timeout=90)
                expect_editor_status(SAME_SERVER, address, "Accepted")
            except ScenarioFailure as failure:
                failed(f"same-server: {address}", f"{failure}; server participants "
                       f"{one_event(jmap, SAME_SERVER).get('participants')}")
        copies = events_titled(colleague, SAME_SERVER)
        say(f"server: {COLLEAGUE} has {len(copies)} copies, status "
            f"{[status_of(e, COLLEAGUE) for e in copies]}")
        if len(copies) != 1:
            failed("same-server: copies", f"{COLLEAGUE} has {len(copies)} copies")
    finally:
        remove_event(colleague, SAME_SERVER)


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
        if wanted("recurring"):
            alice_recurring(jmap, peer, calendar)
        if wanted("same-server"):
            alice_same_server(jmap, peer, calendar)
        expect_no_errors()
        expect_no_errors("dbus.log")
        expect_no_failures()
    finally:
        tell("done")
        for summary in [summary_of(answer) for answer in ANSWERS] + [RECURRING, SAME_SERVER]:
            remove_event(jmap, summary)


# Bob.


def invitation_cells(summary):
    return [cell for cell in descendants(message_list(), "table cell")
            if summary in (cell.name or "")]


def wait_invitations(summary, more_than, what, timeout=TRANSFER_SECONDS):
    """Wait until bob's message list shows more than `more_than` mails about `summary`.

    Push is off for a Cyrus account, so refresh the folder while waiting.
    """
    deadline = time.monotonic() + timeout
    while len(invitation_cells(summary)) <= more_than:
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"timed out after {timeout}s: {what}")
        menu_item("Folder/Refresh")
        time.sleep(10)
    return invitation_cells(summary)


# Bob's mails about each meeting after his answer. A cancellation can arrive
# before alice reports it.
ANSWERED_CELLS = {}


def answer_invitation(summary, button, calendar):
    """Click `button` ("Accept", ...) in the invitation `summary` in bob's Inbox."""
    cell = wait_invitations(summary, 0, f"the invitation of {summary!r}")[0]
    select_message(cell.name)
    node = wait_for(lambda: find(evolution(), None, button, showing=True),
                    f"the {button} button")
    pick_calendar(calendar)
    do_action(node)
    say(f"clicked {button!r}")
    note = wait_for(lambda: banner("Sent"), "the note of the invitation")
    say(f"the invitation says {note!r}")


def bob_answers(jmap, calendar):
    wait_peer("invites-sent", timeout=TRANSFER_SECONDS * 3)
    select_folder(ACCOUNT, "Inbox")
    for answer, (button, status, _) in ANSWERS.items():
        summary = summary_of(answer)
        answer_invitation(summary, button, calendar)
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
    cells = wait_invitations(summary, 1, "the update in bob's Inbox")
    say(f"bob's message list shows {[cell.name for cell in cells]}")
    select_message(cells[-1].name)
    time.sleep(3)
    screenshot("time-change-received")
    tell("time-change-checked")


def bob_cancel(jmap, answer):
    summary = wait_peer(f"cancelled-{answer}", timeout=TRANSFER_SECONDS * 2)
    before = ANSWERED_CELLS.get(summary, len(invitation_cells(summary)))
    try:
        wait_invitations(summary, before, "the cancellation in bob's Inbox", timeout=90)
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


def bob_recurring(jmap, calendar):
    wait_peer("recurring-sent", timeout=TRANSFER_SECONDS * 3)
    select_folder(ACCOUNT, "Inbox")
    answer_invitation(RECURRING, "Accept", calendar)
    screenshot("recurring-accepted")
    try:
        wait_for(lambda: status_of(one_event(jmap, RECURRING), LIVE_USER) == "accepted",
                 "bob accepted the series on the server of bob")
        say(f"server: bob's copy repeats by {rule_of(one_event(jmap, RECURRING))}")
    except ScenarioFailure as failure:
        failed("recurring: accept at bob", str(failure))
    tell("recurring-answered")
    moved, start = wait_peer("instance-moved", timeout=TRANSFER_SECONDS * 3).split("|")
    try:
        wait_for(lambda: (override(jmap, RECURRING, moved) or {}).get("start") == start,
                 f"occurrence {moved} at {start} on the server of bob", timeout=TRANSFER_SECONDS)
        say(f"server: bob's occurrence {moved} starts {start}")
    except ScenarioFailure as failure:
        events = events_titled(jmap, RECURRING)
        failed("recurring: moved occurrence at bob", f"{failure}; bob has {len(events)} copies, "
               f"overrides {[e.get('recurrenceOverrides') for e in events]}")
    tell("instance-moved-checked")
    cancelled = wait_peer("instance-cancelled", timeout=TRANSFER_SECONDS * 3)
    try:
        wait_for(lambda: (override(jmap, RECURRING, cancelled) or {}).get("excluded"),
                 f"occurrence {cancelled} excluded on the server of bob", timeout=TRANSFER_SECONDS)
        say(f"server: bob's occurrence {cancelled} is excluded, one copy")
    except ScenarioFailure as failure:
        events = events_titled(jmap, RECURRING)
        failed("recurring: cancelled occurrence at bob", f"{failure}; bob has {len(events)} "
               f"copies, overrides {[e.get('recurrenceOverrides') for e in events]}")
    cells = invitation_cells(RECURRING)
    say(f"bob's message list shows {[cell.name for cell in cells]}")
    screenshot("recurring-received")
    tell("instance-cancelled-checked")


def bob_same_server(jmap, calendar):
    summary = wait_peer("same-server-sent", timeout=TRANSFER_SECONDS * 3)
    if not summary:
        return
    select_folder(ACCOUNT, "Inbox")
    answer_invitation(summary, "Accept", calendar)
    try:
        wait_for(lambda: status_of(one_event(jmap, summary), LIVE_USER) == "accepted",
                 "bob accepted on the server of bob")
        say(f"server: bob has one copy of {summary!r}, accepted")
    except ScenarioFailure as failure:
        failed("same-server: bob", str(failure))
    tell("same-server-answered")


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
        if wanted("recurring"):
            bob_recurring(jmap, calendar)
        if wanted("same-server"):
            bob_same_server(jmap, calendar)
        # Alice checks her side after bob's last step; bob's cleanup must wait for it.
        wait_peer("done", timeout=TRANSFER_SECONDS * 3)
        expect_no_errors()
        expect_no_errors("dbus.log")
        expect_no_failures()
    finally:
        for summary in [summary_of(answer) for answer in ANSWERS] + [RECURRING, SAME_SERVER]:
            remove_event(jmap, summary)


def run():
    answer_passwords()
    tell("address", LIVE_USER)
    if INSTANCE == "alice":
        alice()
    else:
        bob()


main(setup, run, component={"alice": "calendar", "bob": "mail"}, instances=("alice", "bob"))
