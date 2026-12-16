# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the colour of a calendar, changed in Evolution and on the server.

1. The server has the calendar "Team" with a colour. Evolution shows the
   calendar with that colour.
2. The user opens the Properties of "Team", picks a colour of the palette and
   clicks OK. The server has the new colour.
   The calendar backend sends the colour with Calendar/set.
3. Another client changes the colour on the server. The user clicks "Refresh
   list of account calendars" in the menu of the account. Evolution shows the new colour, and does not
   send its old colour back to the server.

With --live, the scenario creates the calendar on the real server, and
answers the password dialog of the account first.

The registry reads the calendars of an account only when it starts, when it
goes online, after an edit of the account, and on this refresh. Thus step 3
needs the refresh, as for a CalDAV account.
"""

import configparser
import glob
import os
import time

from scenario import (
    LIVE_PASSWORD,
    LIVE_USER,
    SOURCES,
    Jmap,
    ScenarioFailure,
    authenticate,
    click_at,
    evolution,
    expect_no_errors,
    find,
    main,
    right_click,
    say,
    screenshot,
    source_cell,
    wait_for,
    window,
    write_collection_account,
)

ACCOUNT = "JMAP scenario collection"
CALENDAR = "Team"
SERVER_COLOUR = "#2e8b57"
# A swatch of the GTK 3 palette, and its colour (gtkcolorchooserwidget.c).
PICKED = "Purple"
PICKED_COLOUR = "#9141ac"
OTHER_COLOUR = "#c64600"


def source_colour(name):
    """Return the colour of the JMAP calendar `name` in its source file, or None."""
    cache = os.environ.get("XDG_CACHE_HOME", "")
    paths = glob.glob(os.path.join(SOURCES, "*.source"))
    if cache:
        paths += glob.glob(os.path.join(cache, "evolution", "sources", "**", "*.source"), recursive=True)
    for path in paths:
        parser = configparser.ConfigParser(interpolation=None, strict=False)
        parser.optionxform = str
        try:
            parser.read(path, encoding="utf-8")
        except configparser.Error:
            continue
        if (
            parser.get("Calendar", "BackendName", fallback="") == "jmap"
            and parser.get("Data Source", "DisplayName", fallback="") == name
        ):
            return parser.get("Calendar", "Color", fallback="")
    return None


def server_colour(server, calendar_id):
    """Return the colour of the calendar on the server, in lower case."""
    return ((server.get("Calendar", calendar_id, ["color"]) or {}).get("color") or "").lower()


def colour_button(dialog):
    """Return the button just after the label "Color:" in `dialog`."""
    label = find(dialog, "label", "Color:")
    if label is None:
        raise ScenarioFailure("the Properties have no label 'Color:'")
    return label.parent.getChildAtIndex(label.getIndexInParent() + 1)


def context_menu_item(row, name):
    """Open the context menu of `row` in the source selector and click the item `name`."""
    right_click(wait_for(lambda: source_cell(row), f"{row!r} in the source selector"))
    item = wait_for(
        lambda: find(evolution(), "menu item", prefix=name, showing=True),
        f"the menu item {name!r}",
    )
    click_at(item)


def pick_colour():
    """Pick the swatch PICKED in the Properties of the calendar, and click OK."""
    context_menu_item(CALENDAR, "Properties")
    dialog = wait_for(lambda: window("Calendar Properties"), "the Calendar Properties")
    click_at(colour_button(dialog))
    chooser = wait_for(lambda: window("Pick a Color"), "the colour chooser")
    swatch = wait_for(lambda: find(chooser, "radio button", PICKED, showing=True), f"the swatch {PICKED!r}")
    click_at(swatch)
    screenshot("chooser")
    click_at(find(chooser, "button", "Select"))
    wait_for(lambda: window("Pick a Color") is None, "the colour chooser closes")
    screenshot("properties")
    click_at(find(dialog, "button", "OK"))
    wait_for(lambda: window("Calendar Properties") is None, "the Properties close")
    say(f"picked {PICKED!r} for {CALENDAR!r}")


def _server():
    if LIVE_USER:
        return Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)
    return Jmap()


def setup():
    write_collection_account(ACCOUNT, user=LIVE_USER or None)
    _server().create("Calendar", {"name": CALENDAR, "color": SERVER_COLOUR})
    say(f"setup: calendar {CALENDAR!r} with the colour {SERVER_COLOUR}")


def run():
    if LIVE_USER:
        authenticate(LIVE_PASSWORD, remember=True, label="authentication-request", title="Authentication request")
    server = _server()
    calendar_id = next(i for i, n in server.names("Calendar").items() if n == CALENDAR)
    wait_for(lambda: source_colour(CALENDAR) == SERVER_COLOUR, f"the colour {SERVER_COLOUR} in the source")
    say(f"source: {CALENDAR!r} has the server colour {SERVER_COLOUR}")
    screenshot("server-colour")

    # Step 2: Evolution to the server.
    pick_colour()
    wait_for(lambda: source_colour(CALENDAR) == PICKED_COLOUR, f"the colour {PICKED_COLOUR} in the source")
    wait_for(lambda: server_colour(server, calendar_id) == PICKED_COLOUR, f"the colour {PICKED_COLOUR} on the server")
    say(f"server: {CALENDAR!r} has the colour {PICKED_COLOUR}")

    # Step 3: the server to Evolution.
    server.update("Calendar", calendar_id, {"color": OTHER_COLOUR})
    say(f"other client: {CALENDAR!r} has the colour {OTHER_COLOUR}")
    context_menu_item(ACCOUNT, "Refresh list of account calendars")
    wait_for(lambda: source_colour(CALENDAR) == OTHER_COLOUR, f"the colour {OTHER_COLOUR} in the source")
    say(f"source: {CALENDAR!r} has the colour {OTHER_COLOUR}")
    screenshot("other-client-colour")
    # The new colour causes a "changed" signal in the calendar backend. It must
    # not send the old colour back.
    time.sleep(5)
    found = server_colour(server, calendar_id)
    if found != OTHER_COLOUR:
        raise ScenarioFailure(f"the server has the colour {found}, not {OTHER_COLOUR} of the other client")
    say(f"server: {CALENDAR!r} still has the colour {OTHER_COLOUR}")
    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="calendar")
