# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: "Save" of one occurrence keeps that occurrence in the open editor.

A daily series in Tokyo. The user changes the title of the occurrence of today and
clicks "Save", so the editor stays open. The editor must still show the new title,
and a second save must not undo the first one.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    click_at,
    confirm,
    double_click,
    expect_no_errors,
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

SERIES, FIRST, SECOND = "Daily numbers", "Changed numbers", "Final numbers"
EDITOR = "Appointment"
NOW = time.time()


def day(offset):
    """A start at 10:00 UTC, the time zone of the container."""
    return time.strftime("%Y-%m-%dT19:00:00", time.localtime(NOW + offset * 86400))


def setup():
    write_collection_account()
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
    say("setup: a daily series in Tokyo")


def titles(jmap):
    """The day and the title of each changed occurrence on the server."""
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    changed = jmap.get("CalendarEvent", ids[0]).get("recurrenceOverrides") or {}
    return {day: override.get("title") for day, override in changed.items()}


def run():
    jmap = Jmap()
    name = f"Calendar Event: Summary is {SERIES}."
    double_click(wait_find("Calendar Event", prefix=name, showing=True, timeout=90))
    editor = wait_for(lambda: window(EDITOR), "the editor")
    set_text(wait_for(lambda: text_field(editor, SERIES), "the summary"), FIRST)
    click_at(wait_find("button", "Save", root=editor, showing=True))
    # "This Instance Only" is the first choice of the dialog, and it is active.
    confirm("OK", "which-instances")
    wait_for(lambda: titles(jmap) or None, "the change on the server")
    # The editor reads the occurrence again after the save.
    time.sleep(3)
    screenshot("after-save")
    editor = wait_for(lambda: window(EDITOR), "the open editor")
    field = text_field(editor, FIRST)
    if field is None:
        old = text_field(editor, SERIES) is not None
        raise ScenarioFailure(f"the editor lost the change, it shows the series: {old}")
    say("ok: the editor shows the saved occurrence")
    set_text(field, SECOND)
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    wait_for(lambda: window(EDITOR) is None, "the editor closed")
    wanted = {day(0): SECOND}
    wait_for(lambda: titles(jmap) == wanted, "the second change", seen=lambda: titles(jmap))
    say("ok: the server has the second change, on the same day")
    expect_no_errors()


main(setup, run, component="calendar")
