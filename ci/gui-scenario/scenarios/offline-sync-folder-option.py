# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the folder option "Copy folder content locally for offline
operation" on a folder that is not open.

Without an offline copy, a message that the user never opened cannot open
offline. Evolution then shows "Unable to retrieve message". The folder
option asks for an offline copy of one folder. The folder keeps the option
in its state file. Before it goes offline, Evolution asks on its main thread
if a folder needs a sync. If yes, it asks the user.

The mock has a folder PER_FOLDER with one message. The scenario does not
open the folder in the folder tree. The scenario does these steps:

1. Open the Properties of PER_FOLDER, tick the folder option and close the
   dialog. The folder closes.
2. Go offline, and answer "Synchronize" to the question of Evolution.
3. Open the message of PER_FOLDER. It shows its body, not an error.
4. Go online. No log has an error of evolution-jmap.

With --live, the scenario creates PER_FOLDER and its message on the real
server, and answers the password dialog of the account first.
"""

import json
import os

from scenario import (
    ARTIFACTS,
    LIVE_PASSWORD,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    authenticate,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    folder_cell,
    main,
    menu_item,
    pyatspi,
    right_click,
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
PER_FOLDER = "Projects"
SUBJECT = "Project plan"
BODY = "The plan body is in the offline copy."
FOLDER_OPTION = "Copy folder content locally for offline operation"
FOLDER_PROPERTIES = "Folder Properties"
SYNCHRONIZE = "Synchronize"
SEED_PATH = os.path.join(ARTIFACTS, "offline-sync-folder-option-seed.json")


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
                    {"id": "M4", "name": PER_FOLDER},
                ],
                "emails": [
                    email("M1", "Welcome", "The Inbox message.", "2026-08-01T10:00:00Z"),
                    email("M4", SUBJECT, BODY, "2026-08-02T10:00:00Z"),
                ],
            }
        ]
    }
    os.makedirs(ARTIFACTS, exist_ok=True)
    with open(SEED_PATH, "w", encoding="utf-8") as out:
        json.dump(seed, out)
    return SEED_PATH


def setup():
    if not LIVE_USER:
        write_standalone_mail_account(ACCOUNT)
        say("setup: account sources written")
        return
    write_standalone_mail_account(ACCOUNT, user=LIVE_USER)
    server = Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)
    # A real server makes a new mailbox unsubscribed, and the folder tree hides it.
    mailbox = server.create("Mailbox", {"name": PER_FOLDER, "isSubscribed": True})
    server.create(
        "Email",
        {
            "mailboxIds": {mailbox: True},
            "from": [{"name": "Bob", "email": "bob@example.com"}],
            "to": [{"email": LIVE_USER}],
            "subject": SUBJECT,
            "bodyValues": {"1": {"value": BODY + "\n"}},
            "textBody": [{"partId": "1", "type": "text/plain"}],
        },
    )
    say(f"setup: live account sources written, {PER_FOLDER!r} has {SUBJECT!r}")


def is_ticked(node):
    """A folder option has three states. "Indeterminate" means "as the account"."""
    state = node.getState()
    return state.contains(pyatspi.STATE_CHECKED) and not state.contains(
        pyatspi.STATE_INDETERMINATE
    )


def tick(dialog, label):
    """Tick the check box `label` in `dialog` and raise if it stays clear."""
    box = wait_for(lambda: find(dialog, "check box", label, showing=True), f"check box {label!r}")
    for _ in range(3):
        if is_ticked(box):
            break
        do_action(box)
    wait_for(lambda: is_ticked(box), f"check box {label!r} is ticked")
    say(f"ticked {label!r}")


def shows_text(needle):
    """Return True when a text node of Evolution holds `needle`."""
    for node in descendants(evolution()):
        try:
            if needle in text_of(node):
                return True
        except Exception:  # noqa: BLE001
            continue
    return False


def tick_folder_option(folder):
    """Tick the offline option in the Properties dialog of `folder`."""
    cell = wait_for(lambda: folder_cell(ACCOUNT, folder), f"folder {folder!r} in the folder tree")
    right_click(cell)
    entry = wait_for(
        lambda: find(evolution(), "menu item", prefix="Properties", showing=True),
        f"the Properties item of the {folder!r} menu",
    )
    do_action(entry)
    dialog = wait_for(lambda: window(FOLDER_PROPERTIES), f"the Properties of {folder!r}")
    tick(dialog, FOLDER_OPTION)
    screenshot("folder-option")
    close = wait_for(
        lambda: find(dialog, "push button", "Close", showing=True), "the Close button"
    )
    do_action(close)
    wait_for(lambda: window(FOLDER_PROPERTIES) is None, "the folder Properties close")


def run():
    if LIVE_USER:
        authenticate(LIVE_PASSWORD, remember=True, label="authentication-request")
    # Only the Inbox opens in the folder tree.
    select_folder(ACCOUNT, "Inbox")
    tick_folder_option(PER_FOLDER)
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

    select_folder(ACCOUNT, PER_FOLDER)
    select_message(SUBJECT)
    wait_for(lambda: shows_text(BODY), f"the body of {SUBJECT!r} in the preview while offline")
    if shows_text("Unable to retrieve message"):
        raise ScenarioFailure(f"the preview of {SUBJECT!r} shows an error")
    say(f"offline: {SUBJECT!r} of {PER_FOLDER!r} shows its body")
    screenshot("offline")

    menu_item("File/Work Online")
    say("menu: File > Work Online")
    expect_no_errors()


main(setup, run, mock_args=("--seed", write_seed()))
