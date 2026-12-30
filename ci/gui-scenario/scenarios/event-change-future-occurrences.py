# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user changes an occurrence and all future ones of a series.

- The occurrence of tomorrow has a title of its own. The user opens the occurrence
  of today, changes the title, and saves it for "This and Future Instances".
- The old series must end yesterday, and a new one starts today. The calendar must
  show tomorrow one time. The old series must not keep the occurrence of tomorrow.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    confirm,
    descendants,
    double_click,
    evolution,
    expect_no_errors,
    is_showing,
    main,
    menu_item,
    say,
    screenshot,
    set_text,
    text_field,
    wait_find,
    wait_for,
    window,
    write_collection_account,
)

OLD = "Daily numbers"
OWN = "Board numbers"
NEW = "Weekly numbers"
EDITOR = "Appointment"
NOW = time.time()


def day(offset):
    return time.strftime("%Y-%m-%dT10:00:00", time.localtime(NOW + offset * 86400))


YESTERDAY, TODAY, TOMORROW = day(-1), day(0), day(1)


def setup():
    write_collection_account()
    Jmap().create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "event-change-future-occurrences",
            "calendarIds": {"CAL1": True},
            "title": OLD,
            "start": YESTERDAY,
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 4},
            "recurrenceOverrides": {TOMORROW: {"title": OWN}},
        },
    )
    say("setup: a daily series, and tomorrow has a title of its own")


def shown():
    """The titles of the events in the view."""
    prefix = "Calendar Event: Summary is "
    names = [node.name or "" for node in descendants(evolution()) if is_showing(node)]
    return sorted(
        name.removeprefix(prefix).split(".")[0] for name in names if name.startswith(prefix)
    )


def server_events(jmap):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    events = [jmap.get("CalendarEvent", event_id) for event_id in ids]
    return sorted(events, key=lambda event: event["start"])


def run():
    jmap = Jmap()
    name = f"Calendar Event: Summary is {OLD}."
    double_click(wait_find("Calendar Event", prefix=name, showing=True, timeout=90))
    editor = wait_for(lambda: window(EDITOR), "the editor")
    set_text(wait_for(lambda: text_field(editor, OLD), "the summary"), NEW)
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    click_at(wait_find("radio button", "This and Future Instances", showing=True))
    confirm("OK", "which-instances")
    wait_for(lambda: window(EDITOR) is None, "the editor closed")
    events = wait_for(
        lambda: (lambda events: events if len(events) == 2 else None)(server_events(jmap)),
        "two series on the server",
    )
    wait_for(lambda: shown() == [NEW], "today with the new title", seen=shown)
    screenshot("today")
    menu_item("View/Next")
    # The view of the day before can still show for a moment.
    time.sleep(3)
    screenshot("tomorrow")
    if shown() != [NEW]:
        raise ScenarioFailure(f"the calendar shows {shown()} tomorrow, not only {NEW!r}")
    seen = [
        (event["title"], event["start"], event["recurrenceRule"].get("count")) for event in events
    ]
    if seen != [(OLD, YESTERDAY, 1), (NEW, TODAY, 3)]:
        raise ScenarioFailure(f"the server has {seen}")
    kept = events[0].get("recurrenceOverrides")
    if kept:
        raise ScenarioFailure(f"the old series keeps {kept} after its end")
    say("the calendar and the server have each day one time")
    expect_no_errors()


main(setup, run, component="calendar")
