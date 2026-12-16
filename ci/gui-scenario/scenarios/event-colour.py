# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the colour of one event, set, changed and removed in the event editor.

The editor shows the colour button only when the backend offers the
capability "component-color". The button has no name; its tooltip, which
AT-SPI gives as the description, names it. A click opens a popover with
swatches (role "radio button", "Color: Red r%, Green g%, Blue b%" in GTK 3) and a
"None" button. One click on a swatch sets the colour (EColorChooserWidget).

Checks:
- Swatch orangered: the server event has the colour "orangered".
- Swatch teal: the server event has the colour "teal".
- None: the server event has no colour.
"""

import re
import time

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    click_button,
    descendants,
    double_click,
    evolution,
    expect_no_errors,
    find,
    is_showing,
    main,
    say,
    screenshot,
    wait_find,
    wait_for,
    window,
    write_collection_account,
)

TITLE = "Probe Colour Event"
EVENT_UID = "gui-scenario-event-colour"
EDITOR = "Appointment"
TOOLTIP = "Override color of the event"
# The colours of the palette of the event editor (e-comp-editor-property-parts.c).
SWATCHES = {"orangered": (255, 69, 0), "teal": (0, 128, 128)}


def event():
    return {
        "@type": "Event",
        "version": "2.0",
        "uid": EVENT_UID,
        "calendarIds": {"CAL1": True},
        "title": TITLE,
        "start": time.strftime("%Y-%m-%dT10:00:00"),
        "timeZone": "Etc/UTC",
        "duration": "PT1H",
    }


def setup():
    write_collection_account()
    Jmap().create("CalendarEvent", event())


def event_id(server):
    ids = server.call("CalendarEvent/query", {})["ids"]
    matches = [i for i in ids if server.get("CalendarEvent", i).get("uid") == EVENT_UID]
    if len(matches) != 1:
        raise RuntimeError(f"expected 1 event with uid {EVENT_UID!r}, found {matches}")
    return matches[0]


def colour_button(editor):
    """Return the showing colour button of the editor, or None."""
    for node in descendants(editor):
        try:
            description = node.description or ""
        except Exception:  # noqa: BLE001
            continue
        if description.startswith(TOOLTIP) and is_showing(node):
            return node
    return None


def swatch_text(node):
    try:
        return f"{node.name or ''} {node.description or ''}"
    except Exception:  # noqa: BLE001
        return ""


def names_colour(text, rgb):
    """Whether `text` names `rgb`, as "rgb(r,g,b)" or as "Red r%, Green g%, Blue b%"."""
    if f"rgb({rgb[0]},{rgb[1]},{rgb[2]})" in text:
        return True
    match = re.search(r"Red (\d+)%, Green (\d+)%, Blue (\d+)%", text)
    if match is None:
        return False
    return all(abs(int(p) - c * 100 / 255) <= 1 for p, c in zip(match.groups(), rgb))


def showing_swatch(rgb):
    for node in descendants(evolution(), "radio button"):
        if names_colour(swatch_text(node), rgb) and is_showing(node):
            return node
    return None


def dump_popover():
    """Log the swatches and the windows that AT-SPI shows, to find the popover."""
    app = evolution()
    for i in range(app.childCount):
        child = app.getChildAtIndex(i)
        say(f"window {child.getRoleName()!r} {child.name!r} showing={is_showing(child)}")
    for node in list(descendants(app, "radio button"))[:40]:
        say(f"radio button {swatch_text(node)!r} showing={is_showing(node)}")


def open_editor():
    item = wait_find(
        "Calendar Event", prefix=f"Calendar Event: Summary is {TITLE}", showing=True, timeout=90
    )
    double_click(item)
    return wait_for(lambda: window(EDITOR), f"the editor {EDITOR!r}")


def open_popover(editor):
    button = wait_for(lambda: colour_button(editor), "the colour button of the event")
    click_at(button)
    screenshot("colour-popover")


def pick(editor, name):
    open_popover(editor)
    rgb = SWATCHES[name]
    try:
        swatch = wait_for(lambda: showing_swatch(rgb), f"the swatch {rgb}")
    except ScenarioFailure:
        dump_popover()
        raise
    click_at(swatch)
    wait_for(lambda: showing_swatch(rgb) is None, "the popover closes")
    say(f"picked {name}")


def pick_none(editor):
    open_popover(editor)
    none = wait_for(
        lambda: find(evolution(), "button", "None", showing=True), "the button 'None'"
    )
    click_at(none)
    wait_for(lambda: find(evolution(), "button", "None", showing=True) is None, "the popover closes")
    say("picked None")


def save_and_close(editor):
    click_button(editor, "Save and Close")
    wait_for(lambda: window(EDITOR) is None, "the editor closed")


def wait_for_colour(server, eid, expected):
    def matches():
        found = (server.get("CalendarEvent", eid) or {}).get("color")
        return True if found == expected else None

    try:
        wait_for(matches, f"the server colour {expected!r}", timeout=30)
    except ScenarioFailure:
        screenshot("colour-mismatch")
        raise
    say(f"server: colour {expected!r}")


def run():
    server = Jmap()
    eid = event_id(server)

    editor = open_editor()
    pick(editor, "orangered")
    save_and_close(editor)
    wait_for_colour(server, eid, "orangered")

    editor = open_editor()
    pick(editor, "teal")
    save_and_close(editor)
    wait_for_colour(server, eid, "teal")

    editor = open_editor()
    pick_none(editor)
    save_and_close(editor)
    wait_for_colour(server, eid, None)

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="calendar")
