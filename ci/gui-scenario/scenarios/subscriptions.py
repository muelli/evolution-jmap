# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the Subscriptions page shows and hides an own address book.

1. The JMAP account has the address books "Team Contacts" and "Hidden
   Contacts". An administrator made "Hidden Contacts" with
   `isSubscribed: false`, so Contacts does not show it.
2. The user opens the account editor ("Share…" on "Team Contacts") and goes
   to the Subscriptions page. The box "Address Book: Hidden Contacts" is
   clear. The user selects it. The server has `isSubscribed: true`, and
   "Hidden Contacts" shows in the source selector.
3. The user opens the page again and clears the box. The server has
   `isSubscribed: false`, and "Hidden Contacts" goes from the source
   selector. The address book stays on the server.

No log has an error of evolution-jmap.
"""

import pyatspi

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    dismiss_first_run_dialogs,
    do_action,
    evolution,
    expect_no_errors,
    find,
    main,
    right_click,
    say,
    screenshot,
    source_cell,
    wait_for,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP scenario mail"
EDITOR = "Account Editor"
PAGE = "Subscriptions"
PROMPT = "Mail authentication request"
VISIBLE_BOOK = "Team Contacts"
HIDDEN_BOOK = "Hidden Contacts"
CHECK_BOX = f"Address Book: {HIDDEN_BOOK}"
SHARE_ITEM = "Share…"
# A populate runs after each change. Allow for a slow container.
SIDEBAR_TIMEOUT = 60


def setup():
    write_collection_mail_account(ACCOUNT, book=True)
    server = Jmap()
    server.create("AddressBook", {"name": VISIBLE_BOOK})
    hidden = server.create("AddressBook", {"name": HIDDEN_BOOK, "isSubscribed": False})
    say(f"setup: created {VISIBLE_BOOK!r} and the unsubscribed {HIDDEN_BOOK!r} ({hidden})")


def answer_mail_prompt():
    """Answer the password request of the mail account, which comes once at start.

    The account has no user name, so OK with empty fields connects it. The
    dialog is modal, and the right-click below needs the main window.
    """
    try:
        wait_for(lambda: find(evolution(), "dialog", PROMPT), f"the {PROMPT!r}", timeout=30)
    except ScenarioFailure:
        return
    dismiss_first_run_dialogs()
    wait_for(lambda: find(evolution(), "dialog", PROMPT) is None, f"the {PROMPT!r} closes")


def subscribed_on_server():
    """Return `isSubscribed` of the hidden book on the server."""
    books = Jmap().call("AddressBook/get", {"ids": None})["list"]
    for book in books:
        if book.get("name") == HIDDEN_BOOK:
            return book.get("isSubscribed")
    raise ScenarioFailure(f"{HIDDEN_BOOK!r} is not on the server: {books}")


def open_page():
    """Open the account editor on the Subscriptions page; return the editor and the box."""
    right_click(wait_for(lambda: source_cell(VISIBLE_BOOK), f"{VISIBLE_BOOK!r} in the sidebar"))
    item = wait_for(
        lambda: find(evolution(), "menu item", SHARE_ITEM, showing=True),
        f"the menu item {SHARE_ITEM!r}",
    )
    click_at(item)
    editor = wait_for(lambda: window(EDITOR), "the account editor")
    entry = wait_for(lambda: find(editor, "radio button", PAGE), f"the {PAGE!r} sidebar entry")
    do_action(entry)
    box = wait_for(
        lambda: find(editor, "check box", CHECK_BOX, showing=True),
        f"the box {CHECK_BOX!r}",
    )
    wait_for(
        lambda: box.getState().contains(pyatspi.STATE_SENSITIVE),
        "the Subscriptions page loaded",
    )
    say(f"opened the {PAGE!r} page")
    return editor, box


def close(editor):
    cancel = wait_for(
        lambda: find(editor, "push button", "Cancel", showing=True),
        "the editor Cancel button",
    )
    do_action(cancel)
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")


def is_checked(box):
    return box.getState().contains(pyatspi.STATE_CHECKED)


def set_box(editor, box, checked):
    """Click the box, then wait for the write and for the page to unlock."""
    do_action(box)
    wait_for(lambda: subscribed_on_server() is checked, f"isSubscribed is {checked} on the server")
    box = wait_for(
        lambda: find(editor, "check box", CHECK_BOX, showing=True),
        f"the box {CHECK_BOX!r} after the write",
    )
    wait_for(
        lambda: box.getState().contains(pyatspi.STATE_SENSITIVE) and is_checked(box) == checked,
        f"the box is {'selected' if checked else 'clear'} and unlocked",
    )


def run():
    answer_mail_prompt()

    # Step 1: the unsubscribed book is not in the sidebar.
    wait_for(lambda: source_cell(VISIBLE_BOOK), f"{VISIBLE_BOOK!r} in the sidebar")
    if source_cell(HIDDEN_BOOK) is not None:
        screenshot("hidden-shown")
        raise ScenarioFailure(f"{HIDDEN_BOOK!r} shows before the user subscribes to it")
    say(f"{HIDDEN_BOOK!r} is not in the sidebar")

    # Step 2: select the box.
    editor, box = open_page()
    if is_checked(box):
        raise ScenarioFailure(f"the box {CHECK_BOX!r} is selected for an unsubscribed book")
    set_box(editor, box, True)
    screenshot("subscribed")
    close(editor)
    wait_for(
        lambda: source_cell(HIDDEN_BOOK),
        f"{HIDDEN_BOOK!r} in the sidebar",
        timeout=SIDEBAR_TIMEOUT,
    )
    say(f"{HIDDEN_BOOK!r} shows after the box is selected")

    # Step 3: clear the box.
    editor, box = open_page()
    if not is_checked(box):
        raise ScenarioFailure(f"the box {CHECK_BOX!r} is clear for a subscribed book")
    set_box(editor, box, False)
    close(editor)
    wait_for(
        lambda: source_cell(HIDDEN_BOOK) is None or None,
        f"{HIDDEN_BOOK!r} goes from the sidebar",
        timeout=SIDEBAR_TIMEOUT,
    )
    if subscribed_on_server() is not False:
        raise ScenarioFailure(f"{HIDDEN_BOOK!r} changed on the server after the hide")
    say(f"{HIDDEN_BOOK!r} goes after the box is cleared, and stays on the server")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="addressbook")
