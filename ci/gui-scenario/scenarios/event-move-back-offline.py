# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: an event moves to a different calendar and back offline.

Before the upload, another client gives the event a description. The user also changes
the title offline. The server must get the title and keep the description.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    descendants,
    do_action,
    double_click,
    evolution,
    find,
    is_showing,
    main,
    pyatspi,
    right_click,
    say,
    screenshot,
    set_text,
    text_field,
    wait_find,
    wait_for,
    window,
)
from server_proxy import start_proxy, stop_proxy, write_account_through_proxy

HOME, AWAY = "Work", "Team Two"
OLD, MINE, THEIRS = "Old", "New", "Agenda of the other client"
EDITOR = "Appointment"
FAILED = "Failed to move"


def setup():
    write_account_through_proxy()
    jmap = Jmap()
    jmap.update("Calendar", "CAL1", {"name": HOME})
    jmap.create("Calendar", {"name": AWAY})
    jmap.create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "moved",
            "calendarIds": {"CAL1": True},
            "title": OLD,
            "start": time.strftime("%Y-%m-%dT14:00:00"),
            "timeZone": "Europe/Berlin",
            "duration": "PT1H",
        },
    )
    say("setup: account through the proxy, two calendars and one event")


def events():
    return Jmap().call("CalendarEvent/get", {"ids": None})["list"]


def item():
    prefix = f"Calendar Event: Summary is {OLD}."
    return wait_find("Calendar Event", prefix=prefix, showing=True, timeout=90)


def move_entry():
    for node in descendants(evolution(), "menu item"):
        name = (node.name or "").lower()
        if is_showing(node) and name.startswith("mo") and "calendar" in name:
            return node
    return None


def selector(target):
    for dialog in descendants(evolution(), "dialog"):
        if find(dialog, "table cell", target):
            return dialog
    return None


def alert():
    return find(evolution(), prefix=FAILED, showing=True)


def close_alert():
    node, button = alert(), None
    while node and not button:
        button = find(node, "button", showing=True)
        node = node.parent
    click_at(button)
    wait_for(lambda: not alert(), "the message to go away")


def move(target):
    """Move the event. The first tries can find that the connection is gone."""
    for _ in range(4):
        right_click(item())
        click_at(wait_for(move_entry, "the menu item to move"))
        dialog = wait_for(lambda: selector(target), "the calendar selector")
        find(dialog, "table cell", target).queryComponent().grabFocus()
        button = next(
            node
            for node in descendants(dialog)
            if node.name in ("OK", "Select") and "button" in node.getRoleName()
        )
        wait_for(lambda: button.getState().contains(pyatspi.STATE_SENSITIVE), "OK is sensitive")
        do_action(button)
        # A move has no visible end other than the colour of the event.
        time.sleep(3)
        if not alert():
            say(f"the event is in {target}")
            screenshot(f"moved-to-{target.replace(' ', '-')}")
            return
        close_alert()
    raise ScenarioFailure(f"the event did not move to {target}")


def change_title():
    double_click(item())
    editor = wait_for(lambda: window(EDITOR), "the editor")
    set_text(wait_for(lambda: text_field(editor, OLD), "the summary"), MINE)
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    wait_for(lambda: window(EDITOR) is None, "the editor closed")


def run():
    item()
    before = events()
    stop_proxy()
    say("the server is not reachable")
    move(AWAY)
    move(HOME)
    change_title()
    if events() != before:
        raise ScenarioFailure("the server changed while it is not reachable")
    Jmap().update("CalendarEvent", before[0]["id"], {"description": THEIRS})
    say("the other client changed the description")

    start_proxy()
    wait_for(
        lambda: any(event["title"] == MINE for event in events()),
        "the title of the user on the server",
        timeout=120,
        seen=events,
    )
    # The other calendar can still send its part.
    time.sleep(5)
    screenshot("uploaded")
    after = events()
    if len(after) != 1:
        raise ScenarioFailure(f"the server has {len(after)} events, not 1")
    if after[0]["id"] != before[0]["id"] or list(after[0]["calendarIds"]) != ["CAL1"]:
        raise ScenarioFailure(f"the event is not the one in {HOME}: {after}")
    if after[0]["title"] != MINE or after[0].get("description") != THEIRS:
        raise ScenarioFailure(f"the change of one client is lost: {after}")
    say("online: the server has the title of the user and the text of the other client")
    stop_proxy()


main(setup, run, component="calendar")
