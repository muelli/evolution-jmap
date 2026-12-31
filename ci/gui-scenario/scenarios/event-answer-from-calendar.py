# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user answers invitations in the calendar, with "Send RSVP" of the context menu.

- One meeting is accepted and one is declined. A declined meeting leaves the calendar.
- A series is accepted. A day that has its own title gets the answer too, and keeps its title.
- One day of a series is answered. The other days keep "needs action". A declined day leaves the calendar.
- One day gets a second answer, which replaces the first one.
- The organizer gets one answer for each of these.
"""

import time

from scenario import (
    Jmap, ScenarioFailure, click_at, descendants, dismiss_first_run_dialogs, evolution, expect_no_errors,
    find, is_showing, log_count, main, right_click, say, screenshot, wait_find, wait_for, write_collection_mail_account,
)

PREFIX = "Calendar Event: Summary is "
NOW = time.time()
USER = "alice@example.com"
ONE_DAY = "this instance"
REPLY = r'"sendSchedulingMessages":true'
AUTHENTICATION = "Mail authentication request"


def day(offset, hour):
    return time.strftime(f"%Y-%m-%dT{hour:02}:00:00", time.localtime(NOW + offset * 86400))


# title: (hour, days with a title of their own or None for no series, menu item, (series, today, tomorrow))
CASES = {
    "Lunch": (8, None, "Accept", ("accepted",) * 3),
    "Dinner": (9, None, "Decline", None),
    "Whole series": (10, {1: "Own whole"}, "Accept", ("accepted",) * 3),
    "Maybe today": (11, {1: "Own maybe"}, f"Tentatively accept {ONE_DAY}", ("needs-action", "tentative", "needs-action")),
    "Changed today": (12, {0: "Own today"}, f"Accept {ONE_DAY}", ("needs-action", "accepted", "needs-action")),
    "Not today": (13, {1: "Own not"}, f"Decline {ONE_DAY}", ("needs-action", "excluded", "needs-action")),
}


def setup():
    write_collection_mail_account(calendar=True)
    jmap = Jmap()
    jmap.create("ParticipantIdentity", {"name": "Alice", "calendarAddress": f"mailto:{USER}"})
    for title, (hour, own, _, _) in CASES.items():
        event = {
            "@type": "Event", "version": "2.0", "uid": title.replace(" ", "-"), "calendarIds": {"CAL1": True},
            "title": title, "description": "Agenda", "start": day(0 if own is None else -1, hour),
            "timeZone": "Europe/Berlin", "duration": "PT1H", "isOrigin": False,
            "organizerCalendarAddress": "mailto:vera@example.test",
            "participants": {
                "v": {"@type": "Participant", "name": "Vera", "calendarAddress": "mailto:vera@example.test",
                      "participationStatus": "accepted", "roles": {"owner": True, "attendee": True}},
                "a": {"@type": "Participant", "name": "Alice", "calendarAddress": f"mailto:{USER}",
                      "participationStatus": "needs-action", "expectReply": True, "roles": {"attendee": True}},
            },
        }
        if own is not None:
            event["recurrenceRule"] = {"@type": "RecurrenceRule", "frequency": "daily", "count": 5}
            event["recurrenceOverrides"] = {day(n, hour): {"title": name} for n, name in own.items()}
        jmap.create("CalendarEvent", event)
    say(f"setup: {len(CASES)} invitations")


def event_of(title):
    uid = title.replace(" ", "-")
    ids = Jmap().call("CalendarEvent/query", {})["ids"]
    return next((e for e in (Jmap().get("CalendarEvent", i) for i in ids) if e["uid"] == uid), None)


def answers(title):
    """The answers of the user for the series, today and tomorrow."""
    event = event_of(title)
    if event is None:
        return None

    def status(change):
        if change.get("excluded"):
            return "excluded"
        people = change.get("participants") or event["participants"]
        return change.get("participants/a/participationStatus") or people["a"].get("participationStatus")

    changes = event.get("recurrenceOverrides") or {}
    return tuple(status(changes.get(at) or {}) if at else event["participants"]["a"].get("participationStatus")
                 for at in (None, day(0, CASES[title][0]), day(1, CASES[title][0])))


def answer(title, again=None):
    _, own, item, expected = CASES[title]
    item, expected = again or (item, expected)
    shown = (own or {}).get(0, title)
    replies = log_count(REPLY, log="dbus.log")
    right_click(wait_find("Calendar Event", prefix=PREFIX + shown, showing=True, timeout=90))
    screenshot(f"menu-{title.replace(' ', '-')}")
    click_at(wait_for(lambda: next((n for n in descendants(evolution(), "menu") if n.name == "Send RSVP" and is_showing(n)),
                                   None), "the menu Send RSVP"))
    click_at(wait_for(lambda: next((n for n in descendants(evolution(), "menu item") if n.name == item and is_showing(n)),
                                   None), f"the item {item!r}"))
    say(f"{title}: {item!r}, server: {[(e['id'], e['uid']) for e in Jmap().call('CalendarEvent/get', {'ids': None})['list']]}")
    try:
        wait_for(lambda: answers(title) == expected, f"{title}: the answers {expected} on the server", timeout=15,
                 seen=lambda: answers(title))
    except ScenarioFailure as failure:
        say(f"FAIL {failure}; server: {event_of(title)}")
        return title
    time.sleep(2)
    replies = log_count(REPLY, log="dbus.log") - replies
    if replies != 1:
        say(f"FAIL {title}: {replies} answers went to the organizer")
        return title
    event = event_of(title)
    for offset, name in (own or {}).items():
        change = event["recurrenceOverrides"][day(offset, CASES[title][0])]
        if change.get("title") != name or "description" in change:
            say(f"FAIL {title}: the changed day is {change}")
            return title
    say(f"server: {title}: {expected} {event and event.get('recurrenceOverrides')}")
    return None


def run():
    wait_find("Calendar Event", prefix=PREFIX + "Lunch", showing=True, timeout=90)
    wait_for(lambda: find(evolution(), "dialog", AUTHENTICATION), "the mail authentication request")
    dismiss_first_run_dialogs()
    wait_for(lambda: find(evolution(), "dialog", AUTHENTICATION) is None, "the request closed")
    failed = [title for title in CASES if answer(title)]
    # The day has the title of the series, because it has no other change than the first answer.
    if answer("Maybe today", (f"Accept {ONE_DAY}", ("needs-action", "accepted", "needs-action"))):
        failed.append("Maybe today, second answer")
    time.sleep(4)
    screenshot("answered")
    if failed:
        raise ScenarioFailure(f"wrong answers: {failed}")
    expect_no_errors()


main(setup, run, component="calendar")
