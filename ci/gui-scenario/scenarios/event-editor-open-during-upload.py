# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: an event editor stays open while its offline change uploads.

The calendar goes through fault_proxy.py. The proxy stops, so the server is
not reachable. The user changes the summary and saves, and the editor stays
open. The proxy starts again and the change uploads. Then the user sets
the old summary back in the same editor. The server must get it.
"""

from edit_conflict import EVENT
from scenario import (
    Jmap,
    ScenarioFailure,
    click_button,
    double_click,
    log_count,
    main,
    menu_item,
    say,
    screenshot,
    set_text,
    text_field,
    wait_find,
    wait_for,
    window,
)
from server_proxy import start_proxy, stop_proxy, write_account_through_proxy

OLD = "Team sync"
NEW = "Team sync moved"


def setup():
    write_account_through_proxy()
    event_id = Jmap().create("CalendarEvent", EVENT.item)
    say(f"setup: account through the proxy, event {event_id} created")


def run():
    jmap = Jmap()
    event_id = EVENT.created()

    def title():
        return jmap.get("CalendarEvent", event_id).get("title")

    double_click(
        wait_find("Calendar Event", prefix=f"Calendar Event: Summary is {OLD}", showing=True, timeout=90)
    )
    editor = wait_for(lambda: window("Appointment"), "the event editor")
    field = wait_for(lambda: text_field(editor, OLD), "the summary field")
    screenshot("editor-open")

    stop_proxy()
    say("the server is not reachable")
    set_text(field, NEW)
    # The first save finds that the connection is gone. The next one goes to the cache.
    menu_item("File/Save", "Appointment")
    wait_for(lambda: log_count("saving component failed", "dbus.log"), "the refused save")
    menu_item("File/Save", "Appointment")
    wait_find("Calendar Event", prefix=f"Calendar Event: Summary is {NEW}")
    if title() != OLD:
        raise ScenarioFailure(f"the server has {title()!r} while it is not reachable")
    say("offline: the calendar shows the new summary, the server has the old one")
    screenshot("saved-offline")

    start_proxy()
    wait_for(lambda: title() == NEW, "the offline change on the server", timeout=120)
    say("online: the offline change is on the server")
    if window("Appointment") is None:
        raise ScenarioFailure("the editor closed")

    set_text(field, OLD)
    screenshot("set-back")
    click_button(editor, "Save and Close")
    wait_for(lambda: window("Appointment") is None, "the editor closed")
    wait_for(lambda: title() == OLD, "the old summary on the server")
    screenshot("saved")
    say("server: has the summary that the user set back")
    stop_proxy()


main(setup, run, component="calendar")
