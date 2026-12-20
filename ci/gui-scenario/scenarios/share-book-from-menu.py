# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: "Share…" on the context menu of an address book.

1. The JMAP account has the address books "Personal" and "Zeta Contacts".
   "Personal" comes first in "Item to share", thus a page without a request
   selects it.
2. The user right-clicks "Zeta Contacts" in Contacts and clicks "Share…".
   The account editor opens on the Sharing page, and "Item to share" shows
   "Zeta Contacts".
3. The user closes the editor. The context menu of the local address book
   "Personal" (On This Computer) has no "Share…" item.

No log has an error of evolution-jmap.
"""

import pyatspi

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    descendants,
    dismiss_first_run_dialogs,
    do_action,
    evolution,
    expect_no_errors,
    find,
    is_showing,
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
PROMPT = "Mail authentication request"
BOOK = "Zeta Contacts"
SHARE_ITEM = "Share…"
ESCAPE_KEY = 0xFF1B


def setup():
    write_collection_mail_account(ACCOUNT, book=True)
    book_id = Jmap().create("AddressBook", {"name": BOOK})
    say(f"setup: created the address book {BOOK!r} ({book_id})")


def menu_item(name):
    """Return the showing context menu item `name`, or None."""
    return find(evolution(), "menu item", name, showing=True)


def local_personal_cell():
    """Return the cell of the local "Personal", above the one of the account."""
    cells = [
        cell
        for cell in descendants(evolution(), "table cell")
        if cell.name == "Personal" and is_showing(cell)
    ]
    return cells[0] if len(cells) > 1 else None


def selected_item_name(combo):
    selection = combo.querySelection()
    if selection.nSelectedChildren < 1:
        return ""
    return selection.getSelectedChild(0).name


def showing_combo(editor):
    for combo in descendants(editor, "combo box"):
        if is_showing(combo):
            return combo
    return None


def answer_mail_prompt():
    """Answer the password request of the mail account, which comes once at start.

    The mail view scenarios answer it in `select_folder`. The account has no
    user name, so OK with empty fields connects it. The dialog is modal, and
    the right-clicks below need the main window.
    """
    try:
        wait_for(lambda: find(evolution(), "dialog", PROMPT), f"the {PROMPT!r}", timeout=30)
    except ScenarioFailure:
        return
    dismiss_first_run_dialogs()
    wait_for(lambda: find(evolution(), "dialog", PROMPT) is None, f"the {PROMPT!r} closes")


def run():
    answer_mail_prompt()

    # Step 2: "Share…" on the JMAP book.
    right_click(wait_for(lambda: source_cell(BOOK), f"{BOOK!r} in the source selector"))
    item = wait_for(lambda: menu_item(SHARE_ITEM), f"the menu item {SHARE_ITEM!r}")
    screenshot("menu")
    click_at(item)
    editor = wait_for(lambda: window(EDITOR), "the account editor")
    add = wait_for(
        lambda: find(editor, "push button", "Add…", showing=True),
        "the Sharing page shows",
    )
    wait_for(
        lambda: add.getState().contains(pyatspi.STATE_SENSITIVE),
        "the Sharing page loaded",
    )
    combo = wait_for(lambda: showing_combo(editor), "the Item to share box")
    expected = f"Address Book: {BOOK}"
    wait_for(
        lambda: selected_item_name(combo) == expected,
        f"'Item to share' shows {expected!r}",
    )
    screenshot("sharing-page")
    say(f"the Sharing page opened on {BOOK!r}")
    cancel = wait_for(
        lambda: find(editor, "push button", "Cancel", showing=True),
        "the editor Cancel button",
    )
    do_action(cancel)
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")

    # Step 3: no "Share…" on a book of another backend.
    right_click(wait_for(local_personal_cell, "the local 'Personal' in the source selector"))
    wait_for(lambda: menu_item("Properties"), "the context menu of the local book")
    if menu_item(SHARE_ITEM) is not None:
        screenshot("local-menu")
        raise ScenarioFailure(f"the local address book has {SHARE_ITEM!r}")
    pyatspi.Registry.generateKeyboardEvent(ESCAPE_KEY, None, pyatspi.KEY_SYM)
    wait_for(lambda: menu_item("Properties") is None, "the context menu closes")
    say(f"the local address book has no {SHARE_ITEM!r}")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="addressbook")
