# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user deletes an occurrence and all future ones of a series.

- A guest declined the occurrence of tomorrow, so it has an entry of its own on the
  server. The user deletes the occurrence of today and all future ones.
- The server must end the series yesterday and have no entry for tomorrow. An entry
  after the end is an additional occurrence, so the calendar would show it again.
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

SERIES = "Daily numbers"
SHOWN = f"Calendar Event: Summary is {SERIES}"


def day(offset):
    return time.strftime("%Y-%m-%dT10:00:00", time.localtime(time.time() + offset * 86400))


YESTERDAY, TODAY, TOMORROW = day(-1), day(0), day(1)


def setup():
    write_collection_account()
    Jmap().create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "event-delete-future-occurrences",
            "calendarIds": {"CAL1": True},
            "title": SERIES,
            "start": YESTERDAY,
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "participants": {
                "ann": {
                    "@type": "Participant",
                    "name": "Ann",
                    "calendarAddress": "mailto:ann@example.com",
                    "roles": {"attendee": True},
                }
            },
            "recurrenceOverrides": {
                TOMORROW: {"participants/ann/participationStatus": "declined"}
            },
        },
    )
    say("setup: a daily series, and a guest declined tomorrow")


def is_shown():
    return any(
        (node.name or "").startswith(SHOWN) and is_showing(node)
        for node in descendants(evolution())
    )


def server_event(jmap):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if len(ids) != 1:
        raise ScenarioFailure(f"the server has {len(ids)} events, not 1")
    return jmap.get("CalendarEvent", ids[0])


def run():
    jmap = Jmap()
    wait_for(is_shown, "the occurrence of today in the calendar", timeout=90)
    right_click(wait_find("Calendar Event", prefix=SHOWN, showing=True))
    click_at(wait_find("menu item", prefix="Delete This and Future", showing=True))
    confirm("Delete", "delete")
    event = wait_for(
        lambda: (lambda event: event if event["recurrenceRule"].get("until") else None)(
            server_event(jmap)
        ),
        "the new end of the series on the server",
    )
    until, overrides = event["recurrenceRule"]["until"], event.get("recurrenceOverrides")
    say(f"server: the series ends at {until}, overrides {overrides}")
    if not YESTERDAY <= until < TODAY:
        raise ScenarioFailure(f"the series ends at {until}, not before {TODAY}")
    wait_for(lambda: not is_shown(), "today without the occurrence")
    screenshot("today")
    menu_item("View/Next")
    # The view of the day before can still show for a moment.
    time.sleep(3)
    screenshot("tomorrow")
    if is_shown():
        raise ScenarioFailure("the calendar still shows the occurrence of tomorrow")
    if overrides:
        raise ScenarioFailure(f"the server keeps {overrides} after the end of the series")
    say("the calendar and the server have no occurrence after yesterday")
    expect_no_errors()


main(setup, run, component="calendar")
