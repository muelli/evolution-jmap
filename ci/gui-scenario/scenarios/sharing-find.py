# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the Add Share dialog names the person that Find picked.

1. Alice opens Find from the Add Share dialog and picks bob. The person entry
   holds the id of bob, and a line below it shows his name and address.
2. She types in the entry. The line goes away, because a typed text is no pick.
3. She picks bob again and confirms. The server shares the address book with
   bob, and the page lists him.
"""

import pyatspi

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    click_button,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    is_showing,
    main,
    right_click,
    say,
    screenshot,
    set_text,
    source_cell,
    text_of,
    wait_find,
    wait_for,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP scenario mail"
EDITOR = "Account Editor"
PROMPT = "Mail authentication request"
BOOK = "Find Contacts"
SHARE_ITEM = "Share…"
ADD_DIALOG = "Add Share"
FIND_DIALOG = "Find Person"
PRINCIPAL = "bob@example.com"
NOTE = "Picked with Find: "


def setup():
    write_collection_mail_account(ACCOUNT, book=True)
    Jmap().create("AddressBook", {"name": BOOK})


def answer_mail_prompt():
    """Answer the password request of the mail account, which comes once at start."""
    try:
        wait_for(lambda: find(evolution(), "dialog", PROMPT), f"the {PROMPT!r}", timeout=30)
    except ScenarioFailure:
        return
    ok = wait_for(lambda: find(evolution(), "push button", "OK", showing=True), "the OK button")
    do_action(ok)
    wait_for(lambda: find(evolution(), "dialog", PROMPT) is None, f"the {PROMPT!r} closes")


def open_sharing_page():
    right_click(wait_for(lambda: source_cell(BOOK), f"{BOOK!r} in the source selector"))
    click_at(
        wait_for(
            lambda: find(evolution(), "menu item", SHARE_ITEM, showing=True),
            f"the menu item {SHARE_ITEM!r}",
        )
    )
    return wait_for(lambda: window(EDITOR), "the account editor")


def notes(dialog):
    """Return the texts of the showing lines that name a picked person."""
    return [
        text
        for bar in descendants(dialog, "status bar")
        if is_showing(bar) and (text := bar.name or text_of(bar)).startswith(NOTE)
    ]


def pick(dialog):
    """Search for bob in Find and select him."""
    click_button(dialog, "Find…")
    picker = wait_for(lambda: window(FIND_DIALOG), f"the {FIND_DIALOG!r} dialog")
    set_text(wait_for(lambda: find(picker, "text"), "the search entry"), PRINCIPAL)
    click_button(picker, "Search")
    click_at(
        wait_for(
            lambda: find(picker, "table cell", PRINCIPAL, showing=True),
            f"{PRINCIPAL} in the results",
        )
    )
    select = wait_for(lambda: find(picker, "push button", "Select", showing=True), "Select")
    wait_for(lambda: select.getState().contains(pyatspi.STATE_SENSITIVE), "Select sensitive")
    screenshot("find-results")
    click_at(select)
    wait_for(lambda: window(FIND_DIALOG) is None, f"the {FIND_DIALOG!r} dialog closes")


def expect_pick(dialog, entry, principal_id, display):
    wait_for(lambda: text_of(entry) == principal_id, f"the entry holds {principal_id!r}")
    wait_for(lambda: notes(dialog) == [NOTE + display], f"the line {NOTE + display!r}")
    add = wait_find(None, "Add", root=dialog)
    wait_for(
        lambda: add.getState().contains(pyatspi.STATE_SENSITIVE), "the Add button is sensitive"
    )


def run():
    answer_mail_prompt()
    server = Jmap()
    principal_id = server.resolve_principal_id(PRINCIPAL)
    display = server.principal_display(principal_id)

    editor = open_sharing_page()
    add = wait_for(
        lambda: find(editor, "push button", "Add…", showing=True), "the Sharing page shows"
    )
    wait_for(lambda: add.getState().contains(pyatspi.STATE_SENSITIVE), "the Sharing page loaded")
    click_at(add)
    dialog = wait_for(lambda: window(ADD_DIALOG), f"the {ADD_DIALOG!r} dialog")
    entry = wait_for(lambda: find(dialog, "text"), "the person entry")
    if notes(dialog):
        raise ScenarioFailure(f"the dialog names a person before a pick: {notes(dialog)!r}")

    pick(dialog)
    expect_pick(dialog, entry, principal_id, display)
    screenshot("find-picked")
    say(f"the dialog names the picked person: {notes(dialog)[0]!r}")

    set_text(entry, "carol")
    wait_for(lambda: not notes(dialog), "the line goes away when Alice types")

    pick(dialog)
    expect_pick(dialog, entry, principal_id, display)
    click_button(dialog, "Add")
    wait_for(lambda: window(ADD_DIALOG) is None, f"the {ADD_DIALOG!r} dialog closes")
    wait_for(lambda: find(editor, "table cell", display), f"{display!r} on the page")
    book = next(key for key, name in server.names("AddressBook").items() if name == BOOK)
    shared = server.get("AddressBook", book, properties=["shareWith"]).get("shareWith") or {}
    if list(shared) != [principal_id]:
        raise ScenarioFailure(f"the server shares {BOOK!r} with {list(shared)!r}")
    say("the server shares the address book with the picked person")

    do_action(
        wait_for(lambda: find(editor, "push button", "Cancel", showing=True), "the Cancel button")
    )
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")
    expect_no_errors()


main(setup, run, component="addressbook")
