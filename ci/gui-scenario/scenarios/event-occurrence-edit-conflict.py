# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: another client changes a series while the editor of one occurrence is open.

- The user opens the occurrence of today. Another client changes the description of
  the series, and the calendar refreshes. The user changes the title and saves with
  "This Instance Only". The occurrence must get the new title only.
- The same again, but the other client changes the description of the occurrence.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    confirm,
    double_click,
    expect_no_errors,
    log_count,
    main,
    say,
    screenshot,
    set_text,
    text_field,
    wait_find,
    wait_for,
    window,
    write_collection_account,
)

TITLE = "Daily numbers"
EDITOR = "Appointment"
REFRESHED = "reported calendar changes"
TODAY = time.strftime("%Y-%m-%dT10:00:00")
YESTERDAY = time.strftime("%Y-%m-%dT10:00:00", time.localtime(time.time() - 86400))


def setup():
    write_collection_account()
    Jmap().create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "event-occurrence-edit-conflict",
            "calendarIds": {"CAL1": True},
            "title": TITLE,
            "description": "Agenda 1",
            "start": YESTERDAY,
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 3},
        },
    )
    say("setup: account and a series created")


def server_event(jmap):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if len(ids) != 1:
        raise ScenarioFailure(f"the server has {len(ids)} events, not 1")
    return jmap.get("CalendarEvent", ids[0])


def occurrence(event):
    """Return the title and the description of today."""
    today = {**event, **((event.get("recurrenceOverrides") or {}).get(TODAY) or {})}
    return today["title"], today.get("description")


def edit_beside_other_client(jmap, title, shown, patch, new_title, expected):
    """Save a new title in an editor that is older than the change `patch`."""
    name = f"Calendar Event: Summary is {title}."
    double_click(wait_find("Calendar Event", prefix=name, showing=True, timeout=90))
    editor = wait_for(lambda: window(EDITOR), f"the editor {EDITOR!r}")
    field = wait_for(lambda: text_field(editor, title), f"the field with {title!r}")
    wait_for(lambda: text_field(editor, shown), f"the field with {shown!r}")

    refreshes = log_count(REFRESHED, "dbus.log")
    jmap.update("CalendarEvent", server_event(jmap)["id"], patch)
    wait_for(
        lambda: log_count(REFRESHED, "dbus.log") > refreshes,
        "the refresh after the change of the other client",
        timeout=30,
    )
    if text_field(editor, shown) is None:
        raise ScenarioFailure(f"the editor no longer shows {shown!r}")
    say(f"the calendar refreshed, and the open editor still shows {shown!r}")

    set_text(field, new_title)
    screenshot(f"edited-{new_title}")
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    if title == TITLE:
        # "This Instance Only" is the first choice of the dialog, and it is active.
        # Evolution does not ask for an occurrence that has its own version.
        confirm("OK", "which-instances")
    wait_for(lambda: window(EDITOR) is None, "the editor closed")

    def saved():
        event = server_event(jmap)
        return event if occurrence(event)[0] == new_title else None

    event = wait_for(saved, f"the title {new_title!r} on the server")
    if occurrence(event) != (new_title, expected):
        raise ScenarioFailure(f"today is {occurrence(event)!r}, expected {expected!r}")
    if (event["title"], event["description"]) != (TITLE, "Agenda 2"):
        raise ScenarioFailure(f"the series is {event['title']!r}, {event['description']!r}")
    say(f"server: today has {new_title!r} and {expected!r}")


def run():
    jmap = Jmap()
    edit_beside_other_client(
        jmap, TITLE, "Agenda 1", {"description": "Agenda 2"}, "Numbers A", "Agenda 2"
    )
    edit_beside_other_client(
        jmap,
        "Numbers A",
        "Agenda 2",
        {f"recurrenceOverrides/{TODAY}/description": "Agenda 3"},
        "Numbers B",
        "Agenda 3",
    )
    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="calendar")
