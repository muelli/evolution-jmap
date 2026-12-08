# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: a shared mailbox of the two-server lab, used in two Evolutions.

Alice (GUI_SCENARIO_USER) and dave (GUI_SCENARIO_USER_2, also given as
GUI_SCENARIO_COLLEAGUE_USER) use the same server, each in an Evolution.
Before Evolution starts, dave makes the folder "Team <tag>" and shares it
and his Inbox with alice (the Editor level of the Sharing page). Bob is on
the other server: he sends over its SMTP port (GUI_SCENARIO_SMTP_URL,
`smtp://`, with no authentication; GUI_SCENARIO_SMTP_USER is his address).

1. Alice's folder tree shows dave's Inbox and Team under "Shared".
2. Bob mails dave while both Evolutions show dave's Inbox. Dave's server
   has one copy in his Inbox and alice's own account none. Both Evolutions
   must show the message in PUSH_SECONDS.
3. Alice reads the message in dave's Inbox and marks it Important. Dave's
   server has `$seen` and `$flagged`, and dave's Evolution shows the star.
4. Dave moves the message to Team in his Evolution. Alice's Evolution must
   show the move in PUSH_SECONDS: the message leaves dave's Inbox and shows
   in his Team folder, with the star.
5. Alice marks it Unimportant and moves it back to dave's Inbox. Dave's
   Evolution shows it in his Inbox, with no star.

A change that does not show in PUSH_SECONDS fails its case; then the
scenario refreshes the folder and checks again, so that the later cases
still run. At the end, dave removes the shares, the folder and the message.
"""

import os
import smtplib
import time
import urllib.parse
from email.message import EmailMessage

import pyatspi

from scenario import (
    INSTANCE,
    LIVE_PASSWORD,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    descendants,
    do_action,
    expect_no_errors,
    find,
    folder_cells,
    main,
    menu_item,
    message_is_flagged,
    message_list,
    say,
    screenshot,
    select_folder,
    select_message,
    tell,
    wait_find,
    wait_for,
    wait_peer,
    window,
)
from two_server import ACCOUNT, TRANSFER_SECONDS, answer_passwords, server, setup

TAG = str(int(time.time()))
SUBJECT = f"Mail for a shared mailbox {TAG}"
COLLEAGUE = os.environ.get("GUI_SCENARIO_COLLEAGUE_USER", "")
COLLEAGUE_PASSWORD = os.environ.get("GUI_SCENARIO_COLLEAGUE_PASSWORD", "")
SMTP_URL = os.environ.get("GUI_SCENARIO_SMTP_URL", "")
SENDER = os.environ.get("GUI_SCENARIO_SMTP_USER", "")
PRINCIPALS = "urn:ietf:params:jmap:principals"
OWNER = "urn:ietf:params:jmap:principals:owner"
# The rights of the Editor level of the jmap-ui Sharing page for a mailbox.
MAIL_EDITOR = {"mayReadItems": True, "mayAddItems": True, "maySetSeen": True,
               "maySetKeywords": True, "mayRemoveItems": True}
TEAM_PREFIX = "Team "
# The time in which a change of the other user reaches an Evolution by push.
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


def team_of(dave):
    return next((box for name, box in dave.mailboxes().items() if name.startswith(TEAM_PREFIX)), None)


def share(dave, box_ids, principal, rights):
    patch = {box: {f"shareWith/{principal}": rights} for box in box_ids}
    result = dave.call("Mailbox/set", {"update": patch}, extra_using=(PRINCIPALS,))
    if result.get("notUpdated"):
        raise ScenarioFailure(f"dave could not change the share: {result['notUpdated']}")


def remove_team(dave):
    """Remove the Team folders of earlier runs, with their messages."""
    stale = [box["id"] for name, box in dave.mailboxes().items() if name.startswith(TEAM_PREFIX)]
    if stale:
        dave.call("Mailbox/set", {"destroy": stale, "onDestroyRemoveEmails": True})
        say(f"server: dave removed {len(stale)} Team folders")


def setup_shared_mailbox():
    setup()
    if INSTANCE != "alice":
        return
    dave = colleague()
    remove_team(dave)
    # Evolution shows no own folder with isSubscribed false.
    created = dave.call("Mailbox/set", {"create": {"t": {
        "name": f"{TEAM_PREFIX}{TAG}", "parentId": None, "isSubscribed": True}}})
    team = (created.get("created") or {}).get("t", {}).get("id")
    if not team:
        raise ScenarioFailure(f"dave could not make the Team folder: {created}")
    share(dave, [dave.mailbox_id("inbox"), team], principal_of(server()), MAIL_EDITOR)
    say(f"setup: {COLLEAGUE} shares Inbox and {TEAM_PREFIX}{TAG!r} with {LIVE_USER} (Editor)")


# The folder tree of alice.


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


def shown(subject):
    return find(message_list(), "table cell", subject) is not None


def expect_change(case, probe, what, refresh):
    """Wait PUSH_SECONDS for `probe`; else fail `case`, call `refresh` and wait again."""
    try:
        wait_for(probe, what, timeout=PUSH_SECONDS)
        say(f"shown in {PUSH_SECONDS} s: {what}")
        return
    except ScenarioFailure as failure:
        failed(case, str(failure))
    refresh()
    try:
        wait_for(probe, f"{what} after the refresh", timeout=60)
        say(f"shown after the refresh: {what}")
    except ScenarioFailure as failure:
        failed(f"{case} after the refresh", str(failure))


def refresh_folder():
    menu_item("Folder/Refresh")
    say("clicked Folder/Refresh")
    time.sleep(5)


def move_to(heading, folder):
    """Move the selected message to `folder` (of `heading`, or own) with Message/Move to Folder."""
    menu_item("Message/Move to Folder…")
    dialog = wait_for(lambda: window("Move to Folder"), "the Move to Folder dialog")
    tree = wait_find("tree table", "Mail Folder Tree", root=dialog)

    def cells():
        return [cell for cell in descendants(tree, "table cell") if cell.name]

    def target():
        if heading is None:
            return cell_after(cells(), ACCOUNT, folder)
        for parent, name in ((ACCOUNT, "Shared"), ("Shared", heading)):
            node = cell_after(cells(), parent, name)
            if node is None:
                return None
            expand(node)
        return cell_after(cells(), heading, folder)

    cell = wait_for(target, f"{folder!r} in the Move to Folder dialog")
    cell.queryComponent().grabFocus()
    button = wait_find("push button", "Move", root=dialog)
    wait_for(lambda: button.getState().contains(pyatspi.STATE_SENSITIVE), "Move sensitive")
    do_action(button)
    wait_for(lambda: window("Move to Folder") is None, "the Move to Folder dialog closes")
    say(f"moved the message to {folder!r}")


# The server.


def where(dave, subject):
    """Return (names of the mailboxes, keywords) of the copies of `subject` at dave."""
    names = {box["id"]: name for name, box in dave.mailboxes().items()}
    ids = dave.call("Email/query", {"filter": {"subject": subject}})["ids"]
    if not ids:
        return []
    found = dave.call("Email/get", {"ids": ids, "properties": ["subject", "mailboxIds", "keywords"]})
    return [(sorted(names.get(box, box) for box in email["mailboxIds"]),
             sorted(k for k, v in (email.get("keywords") or {}).items() if v))
            for email in found["list"] if email["subject"] == subject]


def expect_server(case, dave, probe, what, subject=SUBJECT):
    try:
        wait_for(lambda: probe(where(dave, subject)), what, timeout=60)
        say(f"server: {what}: {where(dave, subject)}")
    except ScenarioFailure as failure:
        failed(case, f"{failure}; dave has {where(dave, subject)}")


def in_box(name, flagged=None, seen=None):
    def probe(copies):
        if len(copies) != 1 or copies[0][0] != [name]:
            return False
        keywords = copies[0][1]
        return ((flagged is None or ("$flagged" in keywords) == flagged)
                and (seen is None or ("$seen" in keywords) == seen))
    return probe


def send_as_bob(to):
    """Send SUBJECT from bob to `to` over the SMTP port of bob's server."""
    parsed = urllib.parse.urlsplit(SMTP_URL)
    if parsed.scheme != "smtp" or not SENDER:
        raise ScenarioFailure("this scenario needs GUI_SCENARIO_SMTP_URL (smtp://) and _SMTP_USER")
    message = EmailMessage()
    message["From"], message["To"], message["Subject"] = SENDER, to, SUBJECT
    message.set_content("For the team.\n")
    with smtplib.SMTP(parsed.hostname, parsed.port or 25, timeout=30) as smtp:
        smtp.send_message(message)
    say(f"smtp: {SENDER} sent {SUBJECT!r} to {to}")


# The instances.


def alice():
    jmap = server()
    dave = colleague()
    heading = owner_heading(jmap, dave)
    team = team_of(dave)["name"]
    try:
        select_shared(heading, team)
        select_shared(heading, "Inbox")
        screenshot("shared-folders")
        wait_peer("ready", timeout=300)
        # dave's Inbox is open at alice, so only a push can show the new message.
        send_as_bob(COLLEAGUE)
        expect_server("arrival: at dave", dave, in_box("Inbox"), "one copy in dave's Inbox")
        own = jmap.call("Email/query", {"filter": {"subject": SUBJECT}})["ids"]
        if own:
            failed("arrival: copies", f"alice's own account has {len(own)} copies")
        tell("sent", SUBJECT)
        expect_change("arrival: shown at alice", lambda: shown(SUBJECT),
                      f"{SUBJECT!r} in dave's Inbox at alice", refresh_folder)
        select_message(SUBJECT)
        menu_item("Message/Mark As/Important")
        expect_server("flag: at dave", dave, in_box("Inbox", flagged=True, seen=True),
                      "dave's copy is seen and flagged")
        screenshot("flagged")
        tell("flagged")
        wait_peer("moved", timeout=TRANSFER_SECONDS)
        expect_change("move: left dave's Inbox at alice", lambda: not shown(SUBJECT),
                      f"{SUBJECT!r} gone from dave's Inbox at alice", refresh_folder)
        select_shared(heading, team)
        expect_change("move: shown in Team at alice", lambda: shown(SUBJECT),
                      f"{SUBJECT!r} in dave's Team at alice", refresh_folder)
        if shown(SUBJECT) and not message_is_flagged(SUBJECT):
            failed("move: flag kept at alice", "the message in Team shows no star")
        screenshot("moved-at-alice")
        select_message(SUBJECT)
        menu_item("Message/Mark As/Unimportant")
        expect_server("unflag: at dave", dave, in_box(team, flagged=False),
                      "dave's copy in Team is not flagged")
        move_to(heading, "Inbox")
        expect_server("move back: at dave", dave, in_box("Inbox", flagged=False),
                      "dave's copy is in his Inbox again")
        tell("moved-back")
        wait_peer("checked", timeout=TRANSFER_SECONDS)
        expect_no_errors()
        expect_no_errors("dbus.log")
        if FAILURES:
            raise ScenarioFailure(f"failed cases: {FAILURES}")
    finally:
        tell("done")
        ids = dave.call("Email/query", {"filter": {"subject": SUBJECT}})["ids"]
        if ids:
            dave.call("Email/set", {"destroy": ids})
        share(dave, [dave.mailbox_id("inbox")], principal_of(jmap), None)
        remove_team(dave)
        say("cleanup: dave removed the shares, the folder and the message")


def dave():
    jmap = server()
    team = wait_for(lambda: team_of(jmap), "the Team folder of dave")["name"]
    select_folder(ACCOUNT, "Inbox")
    tell("ready")
    try:
        # The tag of each instance is its own start time: take the subject of alice.
        subject = wait_peer("sent", timeout=TRANSFER_SECONDS * 2)
        expect_change("arrival: shown at dave", lambda: shown(subject),
                      f"{subject!r} in dave's Inbox", refresh_folder)
        wait_peer("flagged", timeout=TRANSFER_SECONDS)
        expect_change("flag: shown at dave", lambda: shown(subject) and message_is_flagged(subject),
                      f"the star of {subject!r} at dave", refresh_folder)
        screenshot("flagged-at-dave")
        select_message(subject)
        move_to(None, team)
        expect_server("move: at dave", jmap, in_box(team, flagged=True), "dave's copy is in Team",
                      subject)
        tell("moved")
        wait_peer("moved-back", timeout=TRANSFER_SECONDS * 2)
        expect_change("move back: shown at dave", lambda: shown(subject) and not message_is_flagged(subject),
                      f"{subject!r} in dave's Inbox with no star", refresh_folder)
        screenshot("moved-back-at-dave")
        tell("checked")
        wait_peer("done", timeout=TRANSFER_SECONDS * 2)
        expect_no_errors()
        expect_no_errors("dbus.log")
        if FAILURES:
            raise ScenarioFailure(f"failed cases: {FAILURES}")
    finally:
        tell("checked")


def run():
    answer_passwords()
    if INSTANCE == "alice":
        alice()
    else:
        dave()


main(setup_shared_mailbox, run, instances=("alice", "dave"))
