# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a series stays in the calendar when one of its changed occurrences goes away.

The account has two daily series, and today has a title of its own in each one.

- Another client undoes the change of the first series. Today must show the title of the
  series.
- The user deletes the occurrence of today in the second series. Tomorrow must show both
  series.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    confirm,
    descendants,
    evolution,
    expect_no_errors,
    is_showing,
    main,
    menu_item,
    right_click,
    say,
    screenshot,
    wait_find,
    wait_for,
    write_collection_account,
)

PREFIX = "Calendar Event: Summary is "
UNDONE, DELETED = "Daily numbers", "Daily call"
NOW = time.time()


def day(offset, hour):
    return time.strftime(f"%Y-%m-%dT{hour}:00:00", time.localtime(NOW + offset * 86400))


def setup():
    write_collection_account()
    jmap = Jmap()
    for title, hour in ((UNDONE, 10), (DELETED, 13)):
        jmap.create(
            "CalendarEvent",
            {
                "@type": "Event",
                "version": "2.0",
                "uid": title,
                "calendarIds": {"CAL1": True},
                "title": title,
                "start": day(-1, hour),
                "timeZone": "Europe/Berlin",
                "duration": "PT1H",
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 5},
                "recurrenceOverrides": {day(0, hour): {"title": f"Changed {title}"}},
            },
        )
    say("setup: two daily series, and today has a title of its own in each one")


def event(jmap, uid):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    return next(e for e in (jmap.get("CalendarEvent", i) for i in ids) if e["uid"] == uid)


def shown():
    """The titles of the events in the view."""
    names = [node.name or "" for node in descendants(evolution()) if is_showing(node)]
    return sorted(n.removeprefix(PREFIX).split(".")[0] for n in names if n.startswith(PREFIX))


def expect_shown(expected, what):
    wait_for(lambda: shown() == expected, what, seen=shown)
    # The calendar tells the view about a change with a delay.
    time.sleep(4)
    if shown() != expected:
        raise ScenarioFailure(f"{what}: the calendar shows {shown()}, not {expected}")
    say(f"ok: {what}: {expected}")


def run():
    jmap = Jmap()
    changed = [f"Changed {DELETED}", f"Changed {UNDONE}"]
    wait_for(lambda: shown() == changed, "both series", timeout=90, seen=shown)

    jmap.update("CalendarEvent", event(jmap, UNDONE)["id"], {"recurrenceOverrides": None})
    expect_shown([changed[0], UNDONE], "today after the change of the other client")
    screenshot("undone")

    right_click(wait_find("Calendar Event", prefix=PREFIX + changed[0], showing=True))
    click_at(wait_find("menu item", prefix="Delete This Occurrence", showing=True))
    confirm("Delete", "delete")
    today = day(0, 13)
    wait_for(
        lambda: event(jmap, DELETED)["recurrenceOverrides"][today].get("excluded"),
        "the deletion on the server",
    )
    expect_shown([UNDONE], "today after the deletion")
    menu_item("View/Next")
    expect_shown([DELETED, UNDONE], "tomorrow")
    screenshot("tomorrow")
    expect_no_errors()


main(setup, run, component="calendar")
