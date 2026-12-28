# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: Snooze in the context menu of the message list while offline.

The server offers snooze, and the client knows that from the first menu. Under
"Work Offline", the context menu has no Snooze submenu: Evolution hides a
submenu whose action is insensitive. Online again, a preset snoozes the message.
"""

from scenario import (
    Jmap,
    do_action,
    evolution,
    expect_no_errors,
    find,
    main,
    menu_item,
    popup_menu,
    pyatspi,
    say,
    screenshot,
    select_folder,
    wait_for,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
SUBJECT = "Welcome to jmap-mockd"
PRESET = "For One Hour"
# A submenu of Evolution near Snooze, which is always there.
OTHER_SUBMENU = "Create"
ESCAPE = 0xFF1B


def setup():
    write_standalone_mail_account(ACCOUNT)
    say("setup: account source written")


def snooze_submenu():
    """The Snooze submenu that Evolution shows, or None."""
    return find(evolution(), "menu", "Snooze", showing=True)


def close_popup():
    """Close the context menu with Escape."""
    pyatspi.Registry.generateKeyboardEvent(ESCAPE, None, pyatspi.KEY_SYM)
    wait_for(
        lambda: find(evolution(), "menu", OTHER_SUBMENU, showing=True) is None,
        "the context menu closed",
    )


def offers_snooze():
    """Open the context menu, and tell whether it has a Snooze submenu."""
    popup_menu(SUBJECT)
    wait_for(
        lambda: find(evolution(), "menu", OTHER_SUBMENU, showing=True),
        f"the submenu {OTHER_SUBMENU!r}",
    )
    offered = snooze_submenu() is not None
    screenshot(f"snooze-{offered}")
    close_popup()
    return offered


def run():
    server = Jmap()
    select_folder(ACCOUNT, "Inbox")
    wait_for(offers_snooze, "a context menu with a Snooze submenu")
    say("online: the context menu has a Snooze submenu")

    # The menu action returns before the state of Evolution changes, so each
    # check opens the context menu more than once.
    menu_item("File/Work Offline")
    wait_for(lambda: not offers_snooze(), "a context menu with no Snooze submenu")
    say("offline: the context menu has no Snooze submenu")

    menu_item("File/Work Online")
    wait_for(offers_snooze, "a context menu with a Snooze submenu again")
    popup_menu(SUBJECT)
    submenu = wait_for(snooze_submenu, "the Snooze submenu")
    do_action(wait_for(lambda: find(submenu, "menu item", PRESET), f"the item {PRESET!r}"))
    say(f"online again: Snooze/{PRESET}")
    snoozed = wait_for(lambda: server.mailbox_id_or_none("snoozed"), "a snoozed mailbox")
    wait_for(
        lambda: set(server.emails()[SUBJECT]["mailboxIds"]) == {snoozed},
        f"{SUBJECT!r} only in the snoozed mailbox",
    )
    say(f"server: {SUBJECT!r} is snoozed")
    expect_no_errors()


main(setup, run, mock_args=("--snooze-extension",))
