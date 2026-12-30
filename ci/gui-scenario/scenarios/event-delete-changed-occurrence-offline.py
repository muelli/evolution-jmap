# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user deletes a changed occurrence while the server is not reachable.

- One occurrence of a series has a title of its own. The proxy to the server stops,
  and the user deletes that occurrence.
- The proxy starts again and the deletion uploads. The server must exclude the
  occurrence and keep the others, and the calendar must not show it again.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    confirm,
    descendants,
    evolution,
    log_count,
    main,
    right_click,
    say,
    screenshot,
    wait_find,
    wait_for,
)
from server_proxy import start_proxy, stop_proxy, write_account_through_proxy

SERIES = "Daily numbers"
CHANGED = "Board numbers"
TODAY = time.strftime("%Y-%m-%dT10:00:00")
YESTERDAY = time.strftime("%Y-%m-%dT10:00:00", time.localtime(time.time() - 86400))


def setup():
    write_account_through_proxy()
    Jmap().create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "event-delete-changed-occurrence-offline",
            "calendarIds": {"CAL1": True},
            "title": SERIES,
            "start": YESTERDAY,
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 3},
            "recurrenceOverrides": {TODAY: {"title": CHANGED}},
        },
    )
    say("setup: account through the proxy, and a series with one changed occurrence")


def override_of_today(jmap):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if len(ids) != 1:
        raise ScenarioFailure(f"the server has {len(ids)} events, not 1")
    event = jmap.get("CalendarEvent", ids[0])
    if event["title"] != SERIES:
        raise ScenarioFailure(f"the series has the title {event['title']!r}")
    return event["recurrenceOverrides"][TODAY]


def is_shown():
    name = f"Calendar Event: Summary is {CHANGED}"
    return any((node.name or "").startswith(name) for node in descendants(evolution()))


def delete_occurrence(label):
    name = f"Calendar Event: Summary is {CHANGED}"
    right_click(wait_find("Calendar Event", prefix=name, showing=True))
    click_at(wait_find("menu item", prefix="Delete This Occurrence", showing=True))
    confirm("Delete", label)


def run():
    jmap = Jmap()
    wait_for(is_shown, "the changed occurrence in the calendar", timeout=90)
    stop_proxy()
    say("the server is not reachable")
    # The first try finds that the connection is gone. The next one goes to the cache.
    delete_occurrence("delete")
    wait_for(
        lambda: not is_shown() or log_count("saving component failed", "dbus.log"),
        "the end of the deletion",
    )
    screenshot("after-first-try")
    if is_shown():
        delete_occurrence("delete-again")
    wait_for(lambda: not is_shown(), "the calendar without the occurrence")
    if override_of_today(jmap) != {"title": CHANGED}:
        raise ScenarioFailure("the server changed while it is not reachable")
    say("offline: the calendar does not show the occurrence")
    screenshot("deleted-offline")

    start_proxy()
    wait_for(
        lambda: override_of_today(jmap) == {"excluded": True},
        "the deletion on the server",
        timeout=120,
    )
    say("online: the server excludes the occurrence")
    if is_shown():
        raise ScenarioFailure("the calendar shows the deleted occurrence again")
    screenshot("deleted-online")
    stop_proxy()


main(setup, run, component="calendar")
