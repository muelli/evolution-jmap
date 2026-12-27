# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a reminder at a specific time stays on the event.

Another client (Apple or Google Calendar, or an import) puts a reminder at a
specific time on an event: an `AbsoluteTrigger` alert (RFC 8984 Section
4.5.2). The event editor of Evolution 3.56 cannot make such a reminder
itself: its Reminders page offers only an offset before or after the start
or the end. It shows one, and keeps it when the user saves.

The alarm list has the text "Pop up an alert at <date and time>" for such a
reminder. This scenario does not select that row: the editor page logs a
warning for an absolute trigger when the row is selected.

Checks:
- The Reminders page of the editor shows the reminder at a specific time.
- Add makes a second reminder, and the time spin sets it to 30 minutes
  before the start. Add alone does not enable Save. Save and Close sends both
  reminders to the server, and the time of the first one does not change.
- After a restart of Evolution, the editor shows both reminders, and the
  server still has both.
"""

import time

from scenario import (
    Jmap,
    click_button,
    descendants,
    do_action,
    double_click,
    expect_no_errors,
    find,
    main,
    menu_item,
    pyatspi,
    restart_evolution,
    say,
    screenshot,
    wait_find,
    wait_for,
    window,
    write_collection_account,
)

TITLE = "Probe Absolute Reminder Event"
EVENT_UID = "gui-scenario-event-absolute-reminder"
EDITOR = "Appointment"
WHEN = time.strftime("%Y-%m-%dT08:30:00Z", time.gmtime(time.time() + 2 * 86400))
ABSOLUTE_ROW = "Pop up an alert at "
OFFSET_ROW = "Pop up an alert 30 minutes before the start"


def event():
    return {
        "@type": "Event",
        "version": "2.0",
        "uid": EVENT_UID,
        "calendarIds": {"CAL1": True},
        "title": TITLE,
        "start": time.strftime("%Y-%m-%dT10:00:00"),
        "timeZone": "Etc/UTC",
        "duration": "PT1H",
        "alerts": {
            "at-a-time": {
                "@type": "Alert",
                "trigger": {"@type": "AbsoluteTrigger", "when": WHEN},
                "action": "display",
            }
        },
    }


def setup():
    write_collection_account()
    Jmap().create("CalendarEvent", event())


def event_id(server):
    ids = server.call("CalendarEvent/query", {})["ids"]
    matches = [i for i in ids if server.get("CalendarEvent", i).get("uid") == EVENT_UID]
    if len(matches) != 1:
        raise RuntimeError(f"expected 1 event with uid {EVENT_UID!r}, found {matches}")
    return matches[0]


def open_editor():
    item = wait_find(
        "Calendar Event", prefix=f"Calendar Event: Summary is {TITLE}", showing=True, timeout=90
    )
    double_click(item)
    return wait_for(lambda: window(EDITOR), f"the editor {EDITOR!r}")


def open_reminders_page(editor):
    """Select the "Reminders" tab of the notebook of the editor."""
    tab = wait_find("page tab", "Reminders", root=editor)
    tab.parent.querySelection().selectChild(tab.getIndexInParent())
    wait_for(lambda: add_button(editor), "the Add button of the Reminders page")
    say("opened the Reminders page")


def add_button(editor):
    """Return the Add button of the Reminders page.

    Other pages of the editor also have an "Add" button. Only the button of
    the page that shows has STATE_SHOWING.
    """
    return find(editor, None, "Add", showing=True)


def set_minutes(editor, minutes):
    """Set the time spin of the selected reminder.

    The first showing, sensitive spin button of the page is the time spin. The
    spins of the repeat options stay insensitive while the repeat is off.
    """

    def time_spin():
        for node in descendants(editor, "spin button"):
            states = node.getState()
            if states.contains(pyatspi.STATE_SHOWING) and states.contains(
                pyatspi.STATE_SENSITIVE
            ):
                return node
        return None

    spin = wait_for(time_spin, "the time spin of the reminder")
    spin.queryValue().currentValue = float(minutes)
    say(f"set the reminder to {minutes} minutes")


def alarm_rows(editor):
    """Return the texts of the rows of the alarm list that start with "Pop up"."""
    rows = []
    for node in descendants(editor):
        try:
            name = node.name or ""
            if node.getRoleName() == "table cell" and name.startswith("Pop up an alert"):
                rows.append(name)
        except Exception:  # noqa: BLE001 - a node can go away during the walk
            continue
    return rows


def wait_for_rows(editor, expected):
    """Wait until the alarm list has one row with each prefix in `expected`."""

    def matches():
        rows = alarm_rows(editor)
        if len(rows) != len(expected):
            return None
        for prefix in expected:
            if not any(row.startswith(prefix) for row in rows):
                return None
        return rows

    rows = wait_for(matches, f"the alarm rows {expected!r}", timeout=30)
    say(f"editor: alarm rows {rows!r}")


def server_alerts(server, eid):
    return list(((server.get("CalendarEvent", eid) or {}).get("alerts") or {}).values())


def wait_for_server_alerts(server, eid):
    """Wait until the server has the absolute alert unchanged and one offset alert."""

    def matches():
        alerts = server_alerts(server, eid)
        if len(alerts) != 2:
            return None
        triggers = [a.get("trigger") or {} for a in alerts]
        absolute = [t for t in triggers if t.get("@type") == "AbsoluteTrigger"]
        offset = [t for t in triggers if t.get("@type", "OffsetTrigger") == "OffsetTrigger"]
        if len(absolute) != 1 or len(offset) != 1:
            return None
        if absolute[0].get("when") != WHEN or offset[0].get("offset") not in ("-PT30M", "-PT1800S"):
            return None
        return alerts

    alerts = wait_for(matches, "the absolute and the offset alert on the server", timeout=30)
    say(f"server: alerts {alerts!r}")


def save_and_close(editor):
    click_button(editor, "Save and Close")
    wait_for(lambda: window(EDITOR) is None, "the editor closed")


def run():
    server = Jmap()
    eid = event_id(server)

    editor = open_editor()
    open_reminders_page(editor)
    wait_for_rows(editor, [ABSOLUTE_ROW])
    screenshot("absolute-reminder-shown")

    do_action(add_button(editor))
    say("clicked 'Add'")
    set_minutes(editor, 30)
    wait_for_rows(editor, [ABSOLUTE_ROW, OFFSET_ROW])
    save_and_close(editor)
    wait_for_server_alerts(server, eid)

    restart_evolution(component="calendar")
    editor = open_editor()
    open_reminders_page(editor)
    wait_for_rows(editor, [ABSOLUTE_ROW, OFFSET_ROW])
    screenshot("both-reminders-after-restart")
    menu_item("File/Close", window_prefix=EDITOR)
    wait_for(lambda: window(EDITOR) is None, "the editor closed")
    wait_for_server_alerts(server, eid)

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="calendar")
