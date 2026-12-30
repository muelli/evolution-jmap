# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: "this and all future occurrences" of series in a time zone.

- The user changes a series in Berlin from today on. The new series must keep the
  time zone. In UTC it is one hour wrong after the change to or from summer time.
- The user deletes a series in New York from today on. The occurrence of today must
  go too. The same for a series with the old zone name "US/Eastern".
- The user deletes a series with a count from its first occurrence on. The whole
  event must go.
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
    right_click,
    say,
    screenshot,
    set_text,
    text_field,
    wait_find,
    wait_for,
    window,
    write_collection_account,
)

BERLIN, NEW_TITLE = "Berlin numbers", "Weekly numbers"
NEW_YORK, OLD_NAME, WHOLE = "York numbers", "Eastern numbers", "Counted numbers"
EDITOR = "Appointment"
NOW = time.time()
PREFIX = "Calendar Event: Summary is "


def day(offset, hour):
    return time.strftime(f"%Y-%m-%dT{hour:02}:00:00", time.localtime(NOW + offset * 86400))


# Title: the first day, the hour, the time zone, the rest of the rule. The container
# runs in UTC, and each event is between 9 and 17 h there.
SERIES = {
    BERLIN: (-1, 13, "Europe/Berlin", {}),
    NEW_YORK: (-1, 10, "America/New_York", {}),
    OLD_NAME: (-1, 8, "US/Eastern", {}),
    WHOLE: (0, 11, "Europe/Berlin", {"count": 4}),
}


def setup():
    write_collection_account()
    jmap = Jmap()
    for title, (first, hour, zone, rule) in SERIES.items():
        jmap.create(
            "CalendarEvent",
            {
                "@type": "Event",
                "version": "2.0",
                "uid": title.replace(" ", "-").lower(),
                "calendarIds": {"CAL1": True},
                "title": title,
                "start": day(first, hour),
                "timeZone": zone,
                "duration": "PT1H",
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", **rule},
            },
        )
    say(f"setup: {len(SERIES)} daily series in time zones")


def shown():
    """The titles of the events in the view."""
    names = [node.name or "" for node in descendants(evolution()) if is_showing(node)]
    return sorted(
        name.removeprefix(PREFIX).split(".")[0] for name in names if name.startswith(PREFIX)
    )


def event_cell(title):
    return wait_find("Calendar Event", prefix=f"{PREFIX}{title}.", showing=True, timeout=90)


def server_events(jmap, title):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    events = [jmap.get("CalendarEvent", event_id) for event_id in ids]
    return [event for event in events if event["title"] == title]


def change_from_today(jmap):
    double_click(event_cell(BERLIN))
    editor = wait_for(lambda: window(EDITOR), "the editor")
    set_text(wait_for(lambda: text_field(editor, BERLIN), "the summary"), NEW_TITLE)
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    click_at(wait_find("radio button", "This and Future Instances", showing=True))
    confirm("OK", "which-instances")
    wait_for(lambda: window(EDITOR) is None, "the editor closed")
    new = wait_for(lambda: server_events(jmap, NEW_TITLE) or None, "the new series")[0]
    return check((new["start"], new.get("timeZone")), (day(0, 13), "Europe/Berlin"), "new series")


def delete_from_today(title):
    right_click(event_cell(title))
    click_at(wait_find("menu item", prefix="Delete This and Future", showing=True))
    confirm("Delete", "delete")


def ends_before_today(jmap, title):
    _, hour, _, _ = SERIES[title]
    delete_from_today(title)

    def until():
        ends = [event["recurrenceRule"].get("until") for event in server_events(jmap, title)]
        return ends[0] if ends else None

    try:
        end = wait_for(until, f"the new end of {title!r}", timeout=20)
    except ScenarioFailure:
        say(f"WRONG: {title!r} has no new end on the server")
        return False
    ok = day(-1, hour) <= end < day(0, hour)
    say(f"{'ok' if ok else 'WRONG'}: {title!r} ends at {end}")
    return ok


def whole_event_goes(jmap):
    delete_from_today(WHOLE)
    try:
        wait_for(lambda: not server_events(jmap, WHOLE), "the event gone", timeout=20)
    except ScenarioFailure:
        say(f"WRONG: the server keeps {server_events(jmap, WHOLE)}")
        return False
    say("ok: the counted series is gone")
    return True


def check(seen, wanted, what):
    say(f"{'ok' if seen == wanted else 'WRONG'}: {what}: {seen}")
    return seen == wanted


def run():
    jmap = Jmap()
    wait_for(lambda: shown() == sorted(SERIES), "all series today", timeout=90, seen=shown)
    screenshot("before")
    # Do each step, also after a wrong result: one run then shows each fault.
    good = {
        "change": change_from_today(jmap),
        "New York": ends_before_today(jmap, NEW_YORK),
        "old zone name": ends_before_today(jmap, OLD_NAME),
        "first occurrence": whole_event_goes(jmap),
    }
    try:
        wait_for(lambda: shown() == [NEW_TITLE], "only the new series today", seen=shown)
    finally:
        screenshot("after")
    wrong = [name for name, ok in good.items() if not ok]
    if wrong:
        raise ScenarioFailure(f"wrong on the server: {', '.join(wrong)}")
    say("the calendar and the server agree")
    expect_no_errors()


main(setup, run, component="calendar")
