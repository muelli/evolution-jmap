# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: Snooze on an account that also shows a shared account.

The mock shares mailboxes of a second account (--share). The mock gives
each account its own mailbox ids, so a shared mailbox can have the id of an
own mailbox. Snooze > For One Hour on a message of the inbox makes a new
Snoozed folder. The inbox must stay selected and show its other message.

Before the fix, the client took the shared mailbox with the same id for
the own inbox. It then rebuilt the folder tree, and the selection jumped
to another folder with an empty message list.
"""

from scenario import (
    Jmap,
    ScenarioFailure,
    do_action,
    evolution,
    expect_no_errors,
    find,
    folder_cell,
    main,
    message_list,
    popup_menu,
    pyatspi,
    say,
    screenshot,
    select_folder,
    wait_for,
    window,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
FIRST = "Welcome to jmap-mockd"
SECOND = "Second message"
ESCAPE = 0xFF1B


def setup():
    write_standalone_mail_account(ACCOUNT)
    say("setup: account sources written")


def run():
    server = Jmap()
    if server.mailbox_id_or_none("snoozed") is not None:
        raise ScenarioFailure("the mock already has a snoozed mailbox")
    select_folder(ACCOUNT, "Inbox")
    wait_for(lambda: folder_cell(ACCOUNT, "Shared"), "the Shared folder in the folder tree")
    wait_for(
        lambda: find(message_list(), "table cell", SECOND, showing=True),
        f"{SECOND!r} in the inbox",
    )
    screenshot("inbox-before-snooze")

    popup_menu(FIRST)
    submenu = wait_for(lambda: find(evolution(), "menu", "Snooze"), "the Snooze submenu")
    wait_for(
        lambda: submenu.getState().contains(pyatspi.STATE_SENSITIVE),
        "the Snooze submenu sensitive",
    )
    entry = wait_for(lambda: find(submenu, "menu item", "For One Hour"), "'For One Hour'")
    do_action(entry)
    say("menu Snooze/For One Hour")
    wait_for(lambda: server.mailbox_id_or_none("snoozed"), "a snoozed mailbox on the server")
    if find(evolution(), "menu", "Snooze", showing=True) is not None:
        pyatspi.Registry.generateKeyboardEvent(ESCAPE, None, pyatspi.KEY_SYM)

    wait_for(lambda: folder_cell(ACCOUNT, "Snoozed"), "the Snoozed folder in the folder tree")
    wait_for(
        lambda: find(message_list(), "table cell", FIRST, showing=True) is None,
        f"{FIRST!r} gone from the inbox",
    )
    screenshot("after-snooze")
    if window("Inbox") is None:
        raise ScenarioFailure("the window left the inbox when the Snoozed folder appeared")
    if find(message_list(), "table cell", SECOND, showing=True) is None:
        raise ScenarioFailure(f"the message list lost {SECOND!r} after the snooze")
    say("Evolution: the inbox stays selected and shows the other message")
    expect_no_errors()


main(setup, run, mock_args=("--share", "--snooze-extension"))
