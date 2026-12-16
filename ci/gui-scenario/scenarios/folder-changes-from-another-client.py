# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: another client renames and deletes folders while a folder is open.

A plain JMAP `Mailbox/set` call does what the web interface of a server does.
The steps:

1. The server creates the folders "Projects", "Other" and "Hidden". "Hidden" is
   not subscribed, so the folder tree has no row for it. A message moves to
   "Projects", and Evolution opens "Projects".
2. The server renames "Other". The tree shows the new name.
3. The server renames "Hidden" and then creates "Marker". The tree shows
   "Marker", so Evolution has read the rename too.
4. The server deletes the renamed "Other". The tree drops it.
5. The server renames "Projects", the open folder. The tree and the window
   show the new name.

After each step, the open folder is still selected in the tree, the window
shows it, and its message is in the message list. At the end, the log has no
`tree_selection_model_select_single_row` CRITICAL and no error.
"""

import time

import pyatspi

from scenario import (
    Jmap,
    ScenarioFailure,
    expect_no_errors,
    folder_cell,
    folder_is_open,
    log_count,
    main,
    say,
    screenshot,
    select_folder,
    select_message,
    wait_for,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
SUBJECT = "Second message"
# Evolution reselects a lost folder late, so a check waits this long first.
SETTLE_SECONDS = 3
CRITICAL = r"tree_selection_model_select_single_row"


def setup():
    write_standalone_mail_account(ACCOUNT)
    say("setup: account sources written")


def create_mailbox(server, name, subscribed=True):
    return server.create("Mailbox", {"name": name, "parentId": None, "isSubscribed": subscribed})


def expect_open(folder, step):
    """Fail unless `folder` is selected in the tree and shows its message."""
    time.sleep(SETTLE_SECONDS)
    cell = folder_cell(ACCOUNT, folder)
    if cell is None:
        raise ScenarioFailure(f"{step}: the tree has no row for {folder!r}")
    if not cell.getState().contains(pyatspi.STATE_SELECTED):
        screenshot(f"lost-{folder.lower()}")
        raise ScenarioFailure(f"{step}: the tree lost the selection of the open folder {folder!r}")
    if not folder_is_open(folder):
        raise ScenarioFailure(f"{step}: the window does not show {folder!r}")
    select_message(SUBJECT)
    say(f"{step}: {folder!r} is still open and selected")


def run():
    server = Jmap()
    projects = create_mailbox(server, "Projects")
    other = create_mailbox(server, "Other")
    hidden = create_mailbox(server, "Hidden", subscribed=False)
    message = server.emails()[SUBJECT]["id"]
    server.update("Email", message, {"mailboxIds": {projects: True}})

    select_folder(ACCOUNT, "Inbox")
    wait_for(lambda: folder_cell(ACCOUNT, "Other"), "the folder 'Other' in the tree")
    select_folder(ACCOUNT, "Projects")
    expect_open("Projects", "start")
    screenshot("01-projects-open")

    server.update("Mailbox", other, {"name": "Other renamed"})
    wait_for(lambda: folder_cell(ACCOUNT, "Other renamed"), "the renamed folder in the tree")
    expect_open("Projects", "rename of a different folder")

    server.update("Mailbox", hidden, {"name": "Hidden renamed"})
    create_mailbox(server, "Marker")
    wait_for(lambda: folder_cell(ACCOUNT, "Marker"), "the folder 'Marker' in the tree")
    if folder_cell(ACCOUNT, "Hidden renamed") is not None:
        raise ScenarioFailure("the tree shows a folder that is not subscribed")
    expect_open("Projects", "rename of a folder that is not subscribed")

    destroyed = server.call("Mailbox/set", {"destroy": [other]})
    if other not in (destroyed.get("destroyed") or []):
        raise ScenarioFailure(f"Mailbox/set did not delete 'Other renamed': {destroyed}")
    wait_for(lambda: folder_cell(ACCOUNT, "Other renamed") is None, "the deleted folder gone from the tree")
    expect_open("Projects", "delete of a different folder")

    server.update("Mailbox", projects, {"name": "Projects renamed"})
    wait_for(lambda: folder_cell(ACCOUNT, "Projects renamed"), "the open folder renamed in the tree")
    expect_open("Projects renamed", "rename of the open folder")
    screenshot("02-projects-renamed")

    found = log_count(CRITICAL)
    if found:
        raise ScenarioFailure(f"the log shows {found} {CRITICAL} CRITICAL lines")
    say(f"log: no {CRITICAL} CRITICAL")
    expect_no_errors()


main(setup, run)
