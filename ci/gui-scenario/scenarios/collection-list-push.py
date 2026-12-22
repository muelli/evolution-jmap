# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the list of calendars and address books follows push.

1. The server has the calendar "Team" with a colour. Evolution shows it.
2. Another client renames "Team" and then changes its colour, in two calls.
   Evolution shows the new name with the new colour within 10 s, and the old
   name goes. Nobody clicks "Refresh list of account calendars".
3. Another client creates the address book "Suppliers". Evolution has it
   within 10 s.

The collection backend subscribes to the Calendar and AddressBook changes of
the account. A burst of pushes gives one new listing after 2 s of quiet, at
most 8 s after the first push. Thus 10 s is enough. calendar-colour checks
the same change with the manual refresh.
"""

import configparser
import glob
import os
import time

from scenario import (
    SOURCES,
    Jmap,
    ScenarioFailure,
    expect_no_errors,
    main,
    say,
    screenshot,
    source_cell,
    wait_for,
    write_collection_account,
)

ACCOUNT = "JMAP scenario collection"
CALENDAR = "Team"
RENAMED = "Team Berlin"
SERVER_COLOUR = "#2e8b57"
OTHER_COLOUR = "#c64600"
BOOK = "Suppliers"
# The longest time from a change on the server to the change in Evolution.
PUSH_LIMIT = 10


def jmap_sources(group):
    """Return the parsed JMAP sources with the extension `group`
    ("Calendar" or "Address Book")."""
    cache = os.environ.get("XDG_CACHE_HOME", "")
    paths = glob.glob(os.path.join(SOURCES, "*.source"))
    if cache:
        paths += glob.glob(os.path.join(cache, "evolution", "sources", "**", "*.source"), recursive=True)
    found = []
    for path in paths:
        parser = configparser.ConfigParser(interpolation=None, strict=False)
        parser.optionxform = str
        try:
            parser.read(path, encoding="utf-8")
        except configparser.Error:
            continue
        if parser.get(group, "BackendName", fallback="") == "jmap":
            found.append(parser)
    return found


def source_colour(name):
    """Return the colour of the JMAP calendar `name` in its source file, or None."""
    for parser in jmap_sources("Calendar"):
        if parser.get("Data Source", "DisplayName", fallback="") == name:
            return parser.get("Calendar", "Color", fallback="")
    return None


def has_book(name):
    """Return True when a JMAP address book `name` has a source file."""
    return any(
        p.get("Data Source", "DisplayName", fallback="") == name for p in jmap_sources("Address Book")
    )


def setup():
    write_collection_account(ACCOUNT)
    Jmap().create("Calendar", {"name": CALENDAR, "color": SERVER_COLOUR})
    say(f"setup: calendar {CALENDAR!r} with the colour {SERVER_COLOUR}")


def run():
    server = Jmap()
    calendar_id = next(i for i, n in server.names("Calendar").items() if n == CALENDAR)
    wait_for(lambda: source_colour(CALENDAR) == SERVER_COLOUR, f"the colour {SERVER_COLOUR} in the source")
    wait_for(lambda: source_cell(CALENDAR), f"{CALENDAR!r} in the source selector")
    say(f"source: {CALENDAR!r} has the server colour {SERVER_COLOUR}")
    screenshot("before")

    # Step 2: a rename, then a colour change, as two pushes.
    start = time.monotonic()
    server.update("Calendar", calendar_id, {"name": RENAMED})
    server.update("Calendar", calendar_id, {"color": OTHER_COLOUR})
    say(f"other client: {CALENDAR!r} is now {RENAMED!r} with the colour {OTHER_COLOUR}")
    wait_for(
        lambda: source_colour(RENAMED) == OTHER_COLOUR,
        f"{RENAMED!r} with the colour {OTHER_COLOUR} in the source",
        timeout=PUSH_LIMIT,
    )
    wait_for(
        lambda: source_cell(RENAMED) and source_cell(CALENDAR) is None,
        f"{RENAMED!r} and not {CALENDAR!r} in the source selector",
        timeout=max(1, PUSH_LIMIT - (time.monotonic() - start)),
    )
    say(f"source: {RENAMED!r} has the colour {OTHER_COLOUR} after {time.monotonic() - start:.1f} s")
    screenshot("renamed")
    if source_colour(CALENDAR) is not None:
        raise ScenarioFailure(f"a source with the old name {CALENDAR!r} stays")

    # Step 3: a new address book.
    start = time.monotonic()
    server.create("AddressBook", {"name": BOOK})
    say(f"other client: new address book {BOOK!r}")
    wait_for(lambda: has_book(BOOK), f"the address book {BOOK!r} in the sources", timeout=PUSH_LIMIT)
    say(f"source: {BOOK!r} after {time.monotonic() - start:.1f} s")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="calendar")
