# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: "Share…" on the context menu of a mail folder.

1. The JMAP account has the folders "Alpha Team" and "Zeta Team" next to
   its Inbox. "Zeta Team" comes last of the mail folders in "Item to
   share", thus a page without a request selects another item.
2. The user opens the Inbox, right-clicks "Zeta Team" in the folder tree
   and clicks "Share…". The account editor opens on the Sharing page, and
   "Item to share" shows "Zeta Team", not the open Inbox.
3. The user closes the editor. The context menu of the local Inbox (On This
   Computer) has no "Share…" item.

No log has an error of evolution-jmap.
"""

import pyatspi

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    folder_cell,
    is_showing,
    main,
    right_click,
    say,
    screenshot,
    select_folder,
    wait_for,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP scenario mail"
LOCAL = "On This Computer"
EDITOR = "Account Editor"
FIRST = "Alpha Team"
FOLDER = "Zeta Team"
SHARE_ITEM = "Share…"
ESCAPE_KEY = 0xFF1B


def setup():
    write_collection_mail_account(ACCOUNT)
    server = Jmap()
    for name in (FIRST, FOLDER):
        mailbox_id = server.create_mailbox(name)
        say(f"setup: created the folder {name!r} ({mailbox_id})")


def menu_item(name):
    """Return the showing context menu item `name`, or None."""
    return find(evolution(), "menu item", name, showing=True)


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


def run():
    # Step 2: "Share…" on a JMAP folder that is not the open folder.
    # `select_folder` also answers the password request of the account.
    select_folder(ACCOUNT, "Inbox")
    right_click(
        wait_for(lambda: folder_cell(ACCOUNT, FOLDER), f"{FOLDER!r} in the folder tree")
    )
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
    expected = f"Mail Folder: {FOLDER}"
    wait_for(
        lambda: selected_item_name(combo) == expected,
        f"'Item to share' shows {expected!r}",
    )
    screenshot("sharing-page")
    say(f"the Sharing page opened on {FOLDER!r}")
    cancel = wait_for(
        lambda: find(editor, "push button", "Cancel", showing=True),
        "the editor Cancel button",
    )
    do_action(cancel)
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")

    # Step 3: no "Share…" on a folder of another store.
    right_click(wait_for(lambda: folder_cell(LOCAL, "Inbox"), f"the Inbox of {LOCAL!r}"))
    wait_for(lambda: menu_item("Properties…") or menu_item("Properties"),
             "the context menu of the local Inbox")
    if menu_item(SHARE_ITEM) is not None:
        screenshot("local-menu")
        raise ScenarioFailure(f"the local Inbox has {SHARE_ITEM!r}")
    pyatspi.Registry.generateKeyboardEvent(ESCAPE_KEY, None, pyatspi.KEY_SYM)
    wait_for(
        lambda: menu_item("Properties…") is None and menu_item("Properties") is None,
        "the context menu closes",
    )
    say(f"the local Inbox has no {SHARE_ITEM!r}")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run)
