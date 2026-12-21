# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the account editor adds the JMAP pages to JMAP accounts only.

1. A JMAP account in a collection: the editor has the Vacation Responder,
   Server Filters, Delegates and Sharing pages. The Vacation Responder page
   loads from the server.
2. A standalone JMAP mail account: the editor has the same four pages, and
   the Vacation Responder page loads from the server.
3. A standalone IMAP account: the editor has none of the four pages. This
   step runs first.

Run it with the IMAP oracle: `source ci/dovecot-oracle.sh env` first.
"""

from scenario import (
    ScenarioFailure,
    do_action,
    evolution,
    expect_no_errors,
    find,
    folder_tree,
    is_showing,
    main,
    pyatspi,
    say,
    screenshot,
    select_folder,
    wait_for,
    window,
    write_collection_mail_account,
    write_standalone_imap_account,
    write_standalone_mail_account,
)

COLLECTION_ACCOUNT = "JMAP collection mail"
STANDALONE_ACCOUNT = "JMAP standalone mail"
IMAP_ACCOUNT = "IMAP scenario mail"
EDITOR = "Account Editor"
IDENTITY_PAGE = "Identity"
VACATION_PAGE = "Vacation Responder"
JMAP_PAGES = (VACATION_PAGE, "Server Filters", "Delegates", "Sharing")
CHECK_BOX = "Send automatic replies"
# The X keysym of the Menu key.
MENU_KEY = 0xFF67


def setup():
    write_collection_mail_account(COLLECTION_ACCOUNT)
    write_standalone_mail_account(
        STANDALONE_ACCOUNT, key="standalone", identity=("Bob", "bob@example.com")
    )
    write_standalone_imap_account(IMAP_ACCOUNT)
    say("setup: a JMAP collection, a JMAP standalone and an IMAP account written")


def open_editor(account):
    """Open the account editor of `account` and return it."""
    select_folder(account, "Inbox")
    cell = wait_for(
        lambda: find(folder_tree(), "table cell", account), f"{account!r} in the folder tree"
    )
    cell.queryComponent().grabFocus()
    pyatspi.Registry.generateKeyboardEvent(MENU_KEY, None, pyatspi.KEY_SYM)
    entry = wait_for(
        lambda: find(evolution(), "menu item", "Properties", showing=True),
        "the Properties item of the account menu",
    )
    do_action(entry)
    editor = wait_for(lambda: window(EDITOR), f"the account editor of {account!r}")
    # The editor lists its pages in a sidebar of radio buttons.
    wait_for(
        lambda: find(editor, "radio button", IDENTITY_PAGE),
        f"the {IDENTITY_PAGE!r} sidebar entry of {account!r}",
    )
    say(f"opened the account editor of {account!r}")
    return editor


def close_with_cancel(editor):
    cancel = wait_for(
        lambda: find(editor, "push button", "Cancel", showing=True), "the editor's Cancel button"
    )
    do_action(cancel)
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")


def check_jmap_account(account):
    editor = open_editor(account)
    missing = [page for page in JMAP_PAGES if find(editor, "radio button", page) is None]
    if missing:
        raise ScenarioFailure(f"the editor of the JMAP account {account!r} lacks {missing}")
    say(f"{account!r}: the editor has {list(JMAP_PAGES)}")

    do_action(find(editor, "radio button", VACATION_PAGE))
    check_box = wait_for(
        lambda: (lambda node: node if is_showing(node) else None)(
            find(editor, "check box", CHECK_BOX)
        ),
        f"the {VACATION_PAGE!r} page of {account!r}",
    )
    # The check box turns sensitive only after a load from the server.
    wait_for(
        lambda: check_box.getState().contains(pyatspi.STATE_SENSITIVE),
        f"the {VACATION_PAGE!r} page of {account!r} loads from the server",
    )
    say(f"{account!r}: the {VACATION_PAGE!r} page loaded from the server")
    screenshot(f"vacation-{account.split()[1]}")
    close_with_cancel(editor)


def check_imap_account(account):
    editor = open_editor(account)
    present = [page for page in JMAP_PAGES if find(editor, "radio button", page) is not None]
    screenshot("imap-editor")
    if present:
        raise ScenarioFailure(f"the editor of the IMAP account {account!r} has {present}")
    say(f"{account!r}: the editor has none of {list(JMAP_PAGES)}")
    close_with_cancel(editor)


def run():
    # Each store asks for its password once, when it connects. Connect all
    # three first, so that no request takes the focus from the account menu.
    for account in (IMAP_ACCOUNT, COLLECTION_ACCOUNT, STANDALONE_ACCOUNT):
        select_folder(account, "Inbox")
    check_imap_account(IMAP_ACCOUNT)
    check_jmap_account(COLLECTION_ACCOUNT)
    check_jmap_account(STANDALONE_ACCOUNT)
    expect_no_errors()


main(setup, run)
