# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: an address book shared while Evolution runs shows without a restart.

The server pushes no change of a shared account. A share changes the session
state of the sharee, and each API response carries that state. A response
with a new session state makes the address book backend ask the registry to
populate the account again.

`jmap-mockd --share-later` lists the shared account of the owner only while
it shares something. The steps:

1. Contacts shows the own address book with its contact "Before Share". The
   shared address book is not in the source selector.
2. The owner shares the address book "Shared" with the user. The server adds
   the contact "After Share" to the own address book. Its push makes the
   backend read the changes, and the response has the new session state.
3. The shared address book shows in the source selector. The registry log
   shows the populate request of the backend.
4. The owner withdraws the share, and the server adds "After Withdraw". The
   shared address book goes from the source selector.

No log has an error of evolution-jmap.
"""

from scenario import (
    Jmap,
    ScenarioFailure,
    descendants,
    evolution,
    expect_no_errors,
    is_showing,
    log_count,
    main,
    say,
    screenshot,
    wait_find,
    wait_for,
    write_collection_account,
)

MOCK_ARGS = ("--share-later",)
SHARED_ACCOUNT = "A2"
SHARED_BOOK = "Shared"
# The principal of the user in `--share` mode.
USER_PRINCIPAL = "P-grantee"
POPULATE = "asked the registry to populate the account"
# The backend reads a pushed change at once; the populate takes some seconds.
SHOW_TIMEOUT = 60


def setup():
    write_collection_account()
    own = Jmap()
    book_id = own_book_id(own)
    add_contact(own, book_id, "before-share", "Before Share")
    say(f"setup: collection account written, contact created in {book_id}")


def own_book_id(own):
    return next(i for i, n in own.names("AddressBook").items() if n == "Personal")


def add_contact(own, book_id, uid, full_name):
    own.create(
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


def shared_cell():
    """Return the showing source selector cell of the shared book, or None."""
    for cell in descendants(evolution(), "table cell"):
        name = cell.name or ""
        if (name == SHARED_BOOK or name.endswith(f": {SHARED_BOOK}")) and is_showing(cell):
            return cell
    return None


def own_book_cell():
    """Return the address book of the account, not the local "Personal" above it."""
    cells = [
        cell
        for cell in descendants(evolution(), "table cell")
        if cell.name == "Personal" and is_showing(cell)
    ]
    return cells[-1] if len(cells) > 1 else None


def share(shared, book_id, share_with):
    shared.update("AddressBook", book_id, {"shareWith": share_with})


def run():
    own = Jmap()
    shared = Jmap(account_id=SHARED_ACCOUNT)
    book_id = own_book_id(own)
    shared_book_id = next(i for i, n in shared.names("AddressBook").items() if n == SHARED_BOOK)

    wait_for(own_book_cell, "the address book of the account").queryComponent().grabFocus()
    wait_find("label", "Before Share", showing=True)
    if shared_cell() is not None:
        raise ScenarioFailure("the shared address book shows before the share")
    screenshot("01-before-share")
    say("Contacts shows the own address book, and no shared one")

    populates = log_count(POPULATE, "dbus.log")
    share(shared, shared_book_id, {USER_PRINCIPAL: {"mayRead": True}})
    say(f"server: {SHARED_BOOK!r} is shared with the user")
    add_contact(own, book_id, "after-share", "After Share")

    cell = wait_for(shared_cell, "the shared address book in the source selector", timeout=SHOW_TIMEOUT)
    say(f"the shared address book shows as {cell.name!r}")
    screenshot("02-shared")
    if log_count(POPULATE, "dbus.log") <= populates:
        raise ScenarioFailure(f"dbus.log has no new {POPULATE!r} line")
    say("dbus.log: the backend asked for the populate")

    share(shared, shared_book_id, None)
    say(f"server: the share of {SHARED_BOOK!r} is withdrawn")
    add_contact(own, book_id, "after-withdraw", "After Withdraw")
    wait_for(
        lambda: shared_cell() is None,
        "the shared address book gone from the source selector",
        timeout=SHOW_TIMEOUT,
    )
    screenshot("03-withdrawn")
    say("the shared address book is gone")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="addressbook", mock_args=MOCK_ARGS)
