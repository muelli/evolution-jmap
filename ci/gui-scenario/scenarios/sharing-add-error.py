# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a long share error does not clip in the account editor (item 268(a)).

The server has no Principal/query method, so typing a raw address into the
Add dialog (not Find) fails with a long error. The Sharing page's status bar
must grow the window to show it in full, not clip it.

1. Open "Share…" on the JMAP address book.
2. Click Add, type a raw address, and confirm.
3. The long error shows in the status bar; the account editor window is at
   least as tall as before the error.
"""

import time

import pyatspi

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    click_button,
    do_action,
    evolution,
    expect_no_errors,
    find,
    main,
    right_click,
    say,
    screenshot,
    set_text,
    source_cell,
    wait_for,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP scenario mail"
EDITOR = "Account Editor"
PROMPT = "Mail authentication request"
BOOK = "Contacts"
SHARE_ITEM = "Share…"
ADD_DIALOG = "Add Share"
PRINCIPAL = "bob@example.com"
ERROR_TEXT = (
    "The share could not be added: this server cannot look up an address; "
    "use Find to search for the principal"
)


def setup():
    write_collection_mail_account(ACCOUNT, book=True)
    Jmap().create("AddressBook", {"name": BOOK})


def menu_item(name):
    """Return the showing context menu item `name`, or None."""
    return find(evolution(), "menu item", name, showing=True)


def answer_mail_prompt():
    """Answer the password request of the mail account, which comes once at start."""
    try:
        wait_for(lambda: find(evolution(), "dialog", PROMPT), f"the {PROMPT!r}", timeout=30)
    except ScenarioFailure:
        return
    ok = wait_for(lambda: find(evolution(), "push button", "OK", showing=True), "the OK button")
    do_action(ok)
    wait_for(lambda: find(evolution(), "dialog", PROMPT) is None, f"the {PROMPT!r} closes")


def run():
    answer_mail_prompt()

    right_click(wait_for(lambda: source_cell(BOOK), f"{BOOK!r} in the source selector"))
    item = wait_for(lambda: menu_item(SHARE_ITEM), f"the menu item {SHARE_ITEM!r}")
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

    before = window(EDITOR).queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
    screenshot("sharing-before-error")

    click_at(add)
    dialog = wait_for(lambda: window(ADD_DIALOG), "the Add Share dialog")
    entry = wait_for(lambda: find(dialog, "text"), "the person entry")
    set_text(entry, PRINCIPAL)
    click_button(dialog, "Add")
    wait_for(lambda: window(ADD_DIALOG) is None, "the Add Share dialog closes")

    wait_for(
        lambda: find(editor, "status bar", ERROR_TEXT) is not None,
        "the share error in the status bar",
    )
    time.sleep(1)
    screenshot("sharing-add-error")

    after = window(EDITOR).queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
    if after.height < before.height:
        raise ScenarioFailure(
            f"the editor window shrank on the long error ({before.height} to {after.height})"
        )
    say(f"the window stayed at least as tall for the long error ({before.height} to {after.height})")

    cancel = wait_for(
        lambda: find(editor, "push button", "Cancel", showing=True),
        "the editor Cancel button",
    )
    do_action(cancel)
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")

    expect_no_errors()


main(
    setup,
    run,
    component="addressbook",
    mock_args=("--disable-principal-query",),
)
