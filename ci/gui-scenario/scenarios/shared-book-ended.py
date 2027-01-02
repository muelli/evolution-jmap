# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a share that ends stays while it has a change that is not on the server.

1. The owner shares the address book "Shared", and Contacts shows its contact.
2. The cache gets the mark of an unsent change for that contact.
3. The owner withdraws the share. The address book stays, and an info bar
   tells why. A new start of Evolution shows the info bar again.
4. The user deletes the address book. The dialog is the one for this computer,
   not the one for the server. The address book goes, and the server keeps it.

No log has an error of the registry module.
"""

import glob
import os
import sqlite3

from scenario import (
    Jmap,
    ScenarioFailure,
    confirm,
    descendants,
    evolution,
    expect_no_errors,
    info_bar,
    info_bar_texts,
    is_showing,
    main,
    menu_item,
    restart_evolution,
    say,
    screenshot,
    select_source,
    wait_find,
    wait_for,
    write_collection_account,
)

OWNER_TOKEN = "owner-token"
MOCK_ARGS = ("--share-later", "--bearer-identity", f"{OWNER_TOKEN}:owner@example.test")
SHARED_ACCOUNT = "A2"
SHARED_BOOK = "Shared"
# The principal of the user in `--share` mode.
USER_PRINCIPAL = "P-grantee"
CONTACT = "Contact Of Owner"
# ECache: E_OFFLINE_STATE_LOCALLY_MODIFIED.
LOCALLY_MODIFIED = 2
SHOW_TIMEOUT = 40


def add_contact(server, book_id, uid, full_name):
    server.create(
        "ContactCard",
        {
            "@type": "Card",
            "version": "1.0",
            "uid": uid,
            "addressBookIds": {book_id: True},
            "name": {"full": full_name},
        },
    )
    say(f"server: contact {full_name!r} created")


def book_id_of(server, name):
    return next(i for i, n in server.names("AddressBook").items() if n == name)


def share_with(shared, rights):
    shared.update("AddressBook", book_id_of(shared, SHARED_BOOK), {"shareWith": rights})
    # The server sends no push for a shared account. The next answer of the own one shows it.
    own = Jmap()
    add_contact(own, book_id_of(own, "Personal"), f"push-{bool(rights)}", f"Push {bool(rights)}")


def shared_name():
    """Return the name of the shared address book in the source selector, or None."""
    for cell in descendants(evolution(), "table cell"):
        name = cell.name or ""
        if (name == SHARED_BOOK or name.endswith(f": {SHARED_BOOK}")) and is_showing(cell):
            return name
    return None


def own_book_cell():
    """Return the address book of the account, not the local "Personal" above it."""
    cells = [
        cell
        for cell in descendants(evolution(), "table cell")
        if cell.name == "Personal" and is_showing(cell)
    ]
    return cells[-1] if len(cells) > 1 else None


def mark_unsent():
    """Mark the contact as changed offline in the cache. Return whether a cache has it."""
    pattern = os.path.join(os.environ["XDG_CACHE_HOME"], "evolution", "addressbook", "*", "cache.db")
    for path in glob.glob(pattern):
        connection = sqlite3.connect(path, timeout=5)
        try:
            with connection:
                changed = connection.execute(
                    "UPDATE ECacheObjects SET ECacheState = ? WHERE ECacheOBJ LIKE ?",
                    (LOCALLY_MODIFIED, f"%{CONTACT}%"),
                ).rowcount
        finally:
            connection.close()
        if changed:
            return True
    return False


def setup():
    write_collection_account()
    own = Jmap()
    add_contact(own, book_id_of(own, "Personal"), "before-share", "Before Share")
    shared = Jmap(account_id=SHARED_ACCOUNT, bearer=OWNER_TOKEN)
    add_contact(shared, book_id_of(shared, SHARED_BOOK), "of-owner", CONTACT)


def run():
    shared = Jmap(account_id=SHARED_ACCOUNT, bearer=OWNER_TOKEN)
    # The backend of an open address book sees the change of the session.
    wait_for(own_book_cell, "the address book of the account").queryComponent().grabFocus()
    wait_find("label", "Before Share", showing=True)
    share_with(shared, {USER_PRINCIPAL: {"mayRead": True, "mayWrite": True}})
    name = wait_for(shared_name, "the shared address book", timeout=SHOW_TIMEOUT)
    select_source(name)
    wait_find("label", CONTACT, showing=True)
    screenshot("01-shared")

    wait_for(mark_unsent, "the contact in the cache")
    share_with(shared, None)
    headline = f'Address book "{name}" is no longer shared with you.'
    bar = wait_for(lambda: info_bar(headline), f"the info bar {headline!r}", timeout=SHOW_TIMEOUT)
    texts = info_bar_texts(bar)
    say(f"info bar: {texts}")
    if not any("changes that are not on the server" in text for text in texts):
        raise ScenarioFailure(f"the info bar does not tell the reason: {texts}")
    if shared_name() != name:
        raise ScenarioFailure("the address book is gone")
    screenshot("02-ended")

    restart_evolution("addressbook")
    wait_for(lambda: info_bar(headline), "the info bar after a new start")
    say("the info bar shows again after a new start")

    select_source(name)
    menu_item("Edit/Delete Address Book")
    confirm("Delete", "delete-confirmation")
    wait_for(lambda: shared_name() is None, "the address book gone from the source selector")
    screenshot("03-removed")
    if SHARED_BOOK not in shared.names("AddressBook").values():
        raise ScenarioFailure("the server deleted the address book of the owner")
    say("the address book is gone here, and the server still has it")
    expect_no_errors("dbus.log")


main(setup, run, component="addressbook", mock_args=MOCK_ARGS)
