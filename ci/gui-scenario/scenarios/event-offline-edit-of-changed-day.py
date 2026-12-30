# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user changes a day offline that another client changed before.

A daily series in Tokyo. The editor of today is open when another client gives today
a description of its own, and the calendar refreshes. The user then changes the title
of today offline. The server must get the title and keep the description.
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
    log_count,
    main,
    say,
    screenshot,
    set_text,
    text_field,
    wait_find,
    wait_for,
    window,
)
from server_proxy import start_proxy, stop_proxy, write_account_through_proxy

SERIES, MINE, THEIRS = "Daily numbers", "Board numbers", "Agenda of the other client"
EDITOR = "Appointment"
FAILED = "saving component failed"
REFRESHED = "reported calendar changes"
NOW = time.time()


def day(offset):
    """A start at 10:00 UTC, the time zone of the container."""
    return time.strftime("%Y-%m-%dT19:00:00", time.localtime(NOW + offset * 86400))


def setup():
    write_account_through_proxy()
    Jmap().create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "daily",
            "calendarIds": {"CAL1": True},
            "title": SERIES,
            "start": day(-1),
            "timeZone": "Asia/Tokyo",
            "duration": "PT1H",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 5},
        },
    )
    say("setup: account through the proxy, and a daily series in Tokyo")


def event(jmap):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if len(ids) != 1:
        raise ScenarioFailure(f"the server has {len(ids)} events, not 1")
    return jmap.get("CalendarEvent", ids[0])


def changed_days(jmap):
    """The title and the description of each changed day. The editor also sets defaults."""
    days = event(jmap).get("recurrenceOverrides") or {}
    return {day: (own.get("title"), own.get("description")) for day, own in days.items()}


def shown(title):
    name = f"Calendar Event: Summary is {title}."
    return sum((node.name or "").startswith(name) for node in descendants(evolution()))


def save_and_close(editor):
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    # "This Instance Only" is the first choice of the dialog, and it is active.
    confirm("OK", "which-instances")


def run():
    jmap = Jmap()
    name = f"Calendar Event: Summary is {SERIES}."
    double_click(wait_find("Calendar Event", prefix=name, showing=True, timeout=90))
    editor = wait_for(lambda: window(EDITOR), "the editor")
    field = wait_for(lambda: text_field(editor, SERIES), "the summary")

    refreshes = log_count(REFRESHED, "dbus.log")
    change = {f"recurrenceOverrides/{day(0)}": {"description": THEIRS}}
    jmap.update("CalendarEvent", event(jmap)["id"], change)
    wait_for(
        lambda: log_count(REFRESHED, "dbus.log") > refreshes,
        "the refresh after the change of the other client",
        timeout=30,
    )
    say("the other client changed today, and the editor is still open")

    stop_proxy()
    say("the server is not reachable")
    set_text(field, MINE)
    failures = log_count(FAILED, "dbus.log")
    save_and_close(editor)
    # The first try can find that the connection is gone. The next one goes to the cache.
    wait_for(
        lambda: window(EDITOR) is None or log_count(FAILED, "dbus.log") > failures,
        "the end of the first save",
    )
    if window(EDITOR) is not None:
        save_and_close(editor)
        wait_for(lambda: window(EDITOR) is None, "the editor closed")
    wait_for(lambda: shown(MINE), "the title of the user in the calendar")
    screenshot("saved-offline")
    if changed_days(jmap) != {day(0): (None, THEIRS)}:
        raise ScenarioFailure("the server changed while it is not reachable")
    say("offline: the calendar shows the title of the user")

    start_proxy()
    wanted = {day(0): (MINE, THEIRS)}
    wait_for(
        lambda: changed_days(jmap) == wanted,
        "the title of the user on the server",
        timeout=120,
        seen=lambda: changed_days(jmap),
    )
    screenshot("uploaded")
    if shown(MINE) != 1:
        raise ScenarioFailure(f"the calendar shows the changed day {shown(MINE)} times")
    say("online: the server has the title of the user and the text of the other client")
    stop_proxy()


main(setup, run, component="calendar")
