# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the account option "Synchronize remote mail locally in all
folders" gives an offline copy of a folder that is not open.

Without an offline copy, a message that the user never opened cannot open
offline. Evolution then shows "Unable to retrieve message". The account
option is on the Receiving Options page of the account editor. It is kept
in the `[Offline]` group of the mail account source.

The mock has a folder ALL_FOLDERS with one message. The scenario does not
open the folder in the folder tree. The scenario does these steps:

1. In the account editor, tick the account option and close with OK. The
   mail account source has `StaySynchronized=true`.
2. Open the account editor again. The option is ticked. Close with Cancel.
3. Go offline, and answer "Synchronize" to the question of Evolution.
4. Open the message of ALL_FOLDERS. It shows its body, not an error.
5. Go online. No log has an error of evolution-jmap.
"""

import json
import os
import re

from scenario import (
    ARTIFACTS,
    SOURCES,
    ScenarioFailure,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    folder_cell,
    folder_tree,
    main,
    menu_item,
    pyatspi,
    say,
    screenshot,
    select_folder,
    select_message,
    text_of,
    wait_for,
    window,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
KEY = "scenario"
ALL_FOLDERS = "Archive"
SUBJECT = "Old receipt"
BODY = "The receipt body is in the all-folders copy."
ACCOUNT_OPTION = "Synchronize remote mail locally in all folders"
RECEIVING_OPTIONS = "Receiving Options"
EDITOR = "Account Editor"
SYNCHRONIZE = "Synchronize"
SEED_PATH = os.path.join(ARTIFACTS, "offline-sync-all-folders-seed.json")
# The X keysym of the Menu key.
MENU_KEY = 0xFF67


def write_seed():
    """Write the `--seed` JSON and return its path."""

    def email(mailbox, subject, body, received):
        return {
            "mailboxId": mailbox,
            "from": {"name": "Bob", "email": "bob@example.com"},
            "to": [{"name": "Alice", "email": "alice@example.com"}],
            "subject": subject,
            "textBody": body,
            "receivedAt": received,
        }

    seed = {
        "accounts": [
            {
                "id": "A1",
                "name": "alice@example.com",
                "mailboxes": [
                    {"id": "M1", "name": "Inbox", "role": "inbox"},
                    {"id": "M2", "name": "Sent", "role": "sent"},
                    {"id": "M3", "name": "Drafts", "role": "drafts"},
                    {"id": "M4", "name": ALL_FOLDERS},
                ],
                "emails": [
                    email("M1", "Welcome", "The Inbox message.", "2026-08-01T10:00:00Z"),
                    email("M4", SUBJECT, BODY, "2026-08-03T10:00:00Z"),
                ],
            }
        ]
    }
    os.makedirs(ARTIFACTS, exist_ok=True)
    with open(SEED_PATH, "w", encoding="utf-8") as out:
        json.dump(seed, out)
    return SEED_PATH


def setup():
    # The account editor names the account after the identity, so both have one name.
    write_standalone_mail_account(ACCOUNT, key=KEY, identity=(ACCOUNT, "alice@example.com"))
    say("setup: account sources written")


def is_ticked(node):
    return node.getState().contains(pyatspi.STATE_CHECKED)


def shows_text(needle):
    """Return True when a text node of Evolution holds `needle`."""
    for node in descendants(evolution()):
        try:
            if needle in text_of(node):
                return True
        except Exception:  # noqa: BLE001
            continue
    return False


def press(dialog, name):
    button = wait_for(lambda: find(dialog, "push button", name, showing=True), f"button {name!r}")
    do_action(button)


def open_receiving_options():
    """Open the account editor on its Receiving Options page and return the check box."""
    cell = wait_for(
        lambda: find(folder_tree(), "table cell", ACCOUNT), f"{ACCOUNT!r} in the folder tree"
    )
    cell.queryComponent().grabFocus()
    pyatspi.Registry.generateKeyboardEvent(MENU_KEY, None, pyatspi.KEY_SYM)
    entry = wait_for(
        lambda: find(evolution(), "menu item", "Properties", showing=True),
        "the Properties item of the account menu",
    )
    do_action(entry)
    editor = wait_for(lambda: window(EDITOR), "the account editor")
    page = wait_for(
        lambda: find(editor, "radio button", RECEIVING_OPTIONS),
        f"the {RECEIVING_OPTIONS!r} sidebar entry",
    )
    do_action(page)
    box = wait_for(
        lambda: find(editor, "check box", ACCOUNT_OPTION, showing=True),
        f"check box {ACCOUNT_OPTION!r}",
    )
    return editor, box


def source_keeps_option():
    with open(os.path.join(SOURCES, f"{KEY}-mail.source"), encoding="utf-8") as source:
        return re.search(r"^StaySynchronized=true$", source.read(), re.MULTILINE) is not None


def run():
    # Only the Inbox opens in the folder tree.
    select_folder(ACCOUNT, "Inbox")
    wait_for(lambda: folder_cell(ACCOUNT, ALL_FOLDERS), f"folder {ALL_FOLDERS!r} in the folder tree")

    editor, box = open_receiving_options()
    if is_ticked(box):
        raise ScenarioFailure(f"{ACCOUNT_OPTION!r} is ticked before the user ticks it")
    do_action(box)
    wait_for(lambda: is_ticked(box), f"check box {ACCOUNT_OPTION!r} is ticked")
    screenshot("account-option")
    press(editor, "OK")
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")
    try:
        wait_for(source_keeps_option, "StaySynchronized=true in the mail account source")
    except ScenarioFailure:
        with open(os.path.join(SOURCES, f"{KEY}-mail.source"), encoding="utf-8") as source:
            say(f"source: {source.read()!r}")
        raise
    say("source: StaySynchronized=true")

    editor, box = open_receiving_options()
    if not is_ticked(box):
        raise ScenarioFailure(f"{ACCOUNT_OPTION!r} opens clear after a save with it ticked")
    say("editor: the option opens ticked")
    press(editor, "Cancel")
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")

    select_folder(ACCOUNT, "Inbox")
    menu_item("File/Work Offline")
    say("menu: File > Work Offline")
    # Evolution asks only if a folder needs a sync. The default is no sync.
    button = wait_for(
        lambda: find(evolution(), "push button", SYNCHRONIZE, showing=True),
        "the question 'Synchronize folders locally for offline usage?'",
    )
    do_action(button)
    say(f"question: pressed {SYNCHRONIZE!r}")

    select_folder(ACCOUNT, ALL_FOLDERS)
    select_message(SUBJECT)
    wait_for(lambda: shows_text(BODY), f"the body of {SUBJECT!r} in the preview while offline")
    if shows_text("Unable to retrieve message"):
        raise ScenarioFailure(f"the preview of {SUBJECT!r} shows an error")
    say(f"offline: {SUBJECT!r} of {ALL_FOLDERS!r} shows its body")
    screenshot("offline")

    menu_item("File/Work Online")
    say("menu: File > Work Online")
    expect_no_errors()


main(setup, run, mock_args=("--seed", write_seed()))
