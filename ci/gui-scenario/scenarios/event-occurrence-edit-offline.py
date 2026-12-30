# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user and another client change one occurrence, and the user is offline.

- One occurrence of a series has a title of its own, and its editor is open. Another
  client changes the description of the series, and the calendar refreshes. The user
  changes the description offline. The occurrence must get the text of the user.
- An occurrence of a second series has no change. The user changes its title offline,
  and another client changes the same title. The title of the other client must stay.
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

CHANGED = "Board numbers"
PLAIN = "Stand-up"
MINE = "Stand-up at noon"
THEIRS = "Stand-up by phone"
EDITOR = "Appointment"
FAILED = "saving component failed"
REFRESHED = "reported calendar changes"
NOW = time.time()


def day(offset, hour):
    return time.strftime(f"%Y-%m-%dT{hour}:00:00", time.localtime(NOW + offset * 86400))


CHANGED_TODAY = day(0, "10")
PLAIN_TODAY = day(0, "13")


def series(uid, title, start, overrides):
    return {
        "@type": "Event",
        "version": "2.0",
        "uid": uid,
        "calendarIds": {"CAL1": True},
        "title": title,
        "description": "Agenda 1",
        "start": start,
        "timeZone": "Etc/UTC",
        "duration": "PT1H",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 3},
        "recurrenceOverrides": overrides,
    }


def setup():
    write_account_through_proxy()
    jmap = Jmap()
    own_title = {CHANGED_TODAY: {"title": CHANGED}}
    jmap.create("CalendarEvent", series("changed", "Daily numbers", day(-1, "10"), own_title))
    jmap.create("CalendarEvent", series("plain", PLAIN, day(-1, "13"), {}))
    say("setup: account through the proxy, and two series")


def server_event(jmap, uid):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    events = [jmap.get("CalendarEvent", event_id) for event_id in ids]
    found = [event for event in events if event["uid"] == uid]
    if len(events) != 2 or len(found) != 1:
        raise ScenarioFailure(f"the server has {len(events)} events, {len(found)} of {uid!r}")
    return found[0]


def override(jmap, uid, start):
    return (server_event(jmap, uid).get("recurrenceOverrides") or {}).get(start) or {}


def is_shown(title):
    name = f"Calendar Event: Summary is {title}."
    return any((node.name or "").startswith(name) for node in descendants(evolution()))


def open_editor(title):
    name = f"Calendar Event: Summary is {title}."
    double_click(wait_find("Calendar Event", prefix=name, showing=True, timeout=90))
    return wait_for(lambda: window(EDITOR), f"the editor of {title!r}")


def save_offline(editor, which_instances=False):
    """Save and close. The first try can find that the connection is gone, then save again."""

    def save():
        click_at(wait_find("button", "Save and Close", root=editor, showing=True))
        if which_instances:
            # "This Instance Only" is the first choice of the dialog, and it is active.
            confirm("OK", "which-instances")

    failures = log_count(FAILED, "dbus.log")
    save()
    wait_for(
        lambda: window(EDITOR) is None or log_count(FAILED, "dbus.log") > failures,
        "the end of the first save",
    )
    if window(EDITOR) is not None:
        save()
        wait_for(lambda: window(EDITOR) is None, "the editor closed")


def run():
    jmap = Jmap()
    editor = open_editor(CHANGED)
    field = wait_for(lambda: text_field(editor, "Agenda 1"), "the description")
    refreshes = log_count(REFRESHED, "dbus.log")
    series_id = server_event(jmap, "changed")["id"]
    jmap.update("CalendarEvent", series_id, {"description": "Agenda 2"})
    wait_for(
        lambda: log_count(REFRESHED, "dbus.log") > refreshes,
        "the refresh after the change of the other client",
        timeout=30,
    )
    if text_field(editor, "Agenda 1") is None:
        raise ScenarioFailure("the editor no longer shows the old description")
    say("the calendar refreshed, and the open editor still shows the old description")

    stop_proxy()
    say("the server is not reachable")
    set_text(field, "My agenda")
    save_offline(editor)

    editor = open_editor(PLAIN)
    set_text(wait_for(lambda: text_field(editor, PLAIN), "the summary"), MINE)
    save_offline(editor, which_instances=True)
    wait_for(lambda: is_shown(MINE), "the title of the user in the calendar")
    jmap.update(
        "CalendarEvent",
        server_event(jmap, "plain")["id"],
        {f"recurrenceOverrides/{PLAIN_TODAY}": {"title": THEIRS}},
    )
    if "description" in override(jmap, "changed", CHANGED_TODAY):
        raise ScenarioFailure("the server changed while it is not reachable")
    say("offline: two occurrences changed, and another client changed one of them")
    screenshot("saved-offline")

    start_proxy()
    # The calendar shows the title of the server only after the upload.
    wait_for(
        lambda: not is_shown(MINE) or override(jmap, "plain", PLAIN_TODAY).get("title") == MINE,
        "the upload of the title",
        timeout=120,
    )
    screenshot("uploaded")
    wait_for(
        lambda: override(jmap, "changed", CHANGED_TODAY).get("description") == "My agenda",
        "the description of the user on the server",
        timeout=30,
        seen=lambda: override(jmap, "changed", CHANGED_TODAY),
    )
    if override(jmap, "changed", CHANGED_TODAY)["title"] != CHANGED:
        raise ScenarioFailure("the occurrence lost its own title")
    title = override(jmap, "plain", PLAIN_TODAY).get("title")
    if title != THEIRS or not is_shown(THEIRS):
        raise ScenarioFailure(f"the title of the other client is gone, the server has {title!r}")
    for uid, name, text in (("changed", "Daily numbers", "Agenda 2"), ("plain", PLAIN, "Agenda 1")):
        event = server_event(jmap, uid)
        if (event["title"], event["description"]) != (name, text):
            raise ScenarioFailure(f"the series is {event['title']!r}, {event['description']!r}")
    say("online: the server has the text of the user and the title of the other client")
    stop_proxy()


main(setup, run, component="calendar")
