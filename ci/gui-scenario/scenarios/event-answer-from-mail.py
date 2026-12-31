# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user answers invitations in the mail view. The server has each event already.

- An invitation to only one day of a series: the event gets the answer, and no changed day.
- A cancellation of that day: the event goes from the server.
- A cancellation of a different day: the event stays as it is.
- A series with a changed day that has no answer: the user declines it, and the answer counts for that day too.
"""

import json
import re
import time
import urllib.request

from scenario import (
    Jmap, ScenarioFailure, dismiss_first_run_dialogs, do_action, evolution, evolution_log, expect_no_errors, find,
    main, say, screenshot, select_folder, select_message, wait_for, write_collection_mail_account,
)
from two_server import pick_calendar

ACCOUNT = "JMAP scenario mail"
CALENDAR = "Zebra"
USER = "alice@example.com"
VERA = "vera@example.test"
ZONE = "Europe/Berlin"
START, DAY, OTHER = "2027-02-03T10:00:00", "2027-02-10T10:00:00", "2027-02-17T10:00:00"
# title: (method, day in the mail or None for the series, button)
CASES = {
    "One day": ("REQUEST", DAY, "Accept"),
    "Gone day": ("CANCEL", DAY, "Update"),
    "Kept day": ("CANCEL", OTHER, "Update"),
    "Open series": ("REQUEST", None, "Decline"),
}


def uid_of(title):
    return title.replace(" ", "-").lower()


def component(title, start, method):
    """A `VEVENT` for the day `start`, or for the series if it begins at `start`."""
    digits = start.replace("-", "").replace(":", "")
    return [
        "BEGIN:VEVENT", f"UID:{uid_of(title)}", "DTSTAMP:20270102T030405Z", f"DTSTART;TZID={ZONE}:{digits}",
        "DURATION:PT1H", f"SUMMARY:{title}", f"ORGANIZER;CN=Vera:mailto:{VERA}",
        f"ATTENDEE;CN=Alice;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{USER}", "SEQUENCE:1",
        "RRULE:FREQ=WEEKLY;COUNT=4" if start == START else f"RECURRENCE-ID;TZID={ZONE}:{digits}",
        *(["STATUS:CANCELLED"] if method == "CANCEL" else []), "END:VEVENT",
    ]


def mail(title):
    method, day, _ = CASES[title]
    days = [day] if day else [START, DAY]
    return "\r\n".join([
        f"From: Vera <{VERA}>", f"To: Alice <{USER}>", f"Subject: {title}", "Date: Sat, 02 Jan 2027 03:04:07 +0000",
        f"Message-ID: <{uid_of(title)}@mock.invalid>", "MIME-Version: 1.0",
        f"Content-Type: text/calendar; method={method}; charset=utf-8", "",
        "BEGIN:VCALENDAR", "PRODID:-//Example//Scenario//EN", "VERSION:2.0", f"METHOD:{method}",
        "BEGIN:VTIMEZONE", f"TZID:{ZONE}",
        "BEGIN:STANDARD", "DTSTART:19701025T030000", "TZOFFSETFROM:+0200", "TZOFFSETTO:+0100",
        "RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU", "END:STANDARD",
        "BEGIN:DAYLIGHT", "DTSTART:19700329T020000", "TZOFFSETFROM:+0100", "TZOFFSETTO:+0200",
        "RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU", "END:DAYLIGHT", "END:VTIMEZONE",
        *(line for start in days for line in component(title, start, method)), "END:VCALENDAR", "",
    ]).encode()


def setup():
    write_collection_mail_account(ACCOUNT, calendar=True)
    jmap = Jmap()
    # Evolution has a local calendar "Personal", so the calendar of the account needs a different name.
    jmap.call("Calendar/set", {"update": {"CAL1": {"name": CALENDAR}}})
    jmap.create("ParticipantIdentity", {"name": "Alice", "calendarAddress": f"mailto:{USER}"})
    guests = {
        "v": {"@type": "Participant", "name": "Vera", "calendarAddress": f"mailto:{VERA}",
              "participationStatus": "accepted", "roles": {"owner": True, "attendee": True}},
        "a": {"@type": "Participant", "name": "Alice", "calendarAddress": f"mailto:{USER}",
              "participationStatus": "needs-action", "expectReply": True, "roles": {"attendee": True}},
    }
    inbox = jmap.mailbox_id("inbox")
    upload = jmap._rebased(jmap._session()["uploadUrl"]).replace("{accountId}", jmap.account_id)
    for title, (_, day, _) in CASES.items():
        event = {
            "@type": "Event", "version": "2.0", "uid": uid_of(title), "calendarIds": {"CAL1": True}, "title": title,
            "start": DAY if day else START, "timeZone": ZONE, "duration": "PT1H", "isOrigin": False,
            "organizerCalendarAddress": f"mailto:{VERA}", "participants": guests,
        }
        if day:
            event |= {"recurrenceId": DAY, "recurrenceIdTimeZone": ZONE}
        else:
            event["recurrenceRule"] = {"@type": "RecurrenceRule", "frequency": "weekly", "count": 4}
            event["recurrenceOverrides"] = {
                DAY: {"title": "Own title", "participants/a/participationStatus": "needs-action"},
            }
        jmap.create("CalendarEvent", event)
        request = urllib.request.Request(upload, mail(title), {"Content-Type": "message/rfc822"})
        with urllib.request.urlopen(request) as answer:
            blob = json.load(answer)["blobId"]
        done = jmap.call("Email/import", {"emails": {"m": {"blobId": blob, "mailboxIds": {inbox: True}}}})
        if not done.get("created"):
            raise ScenarioFailure(f"the server refused the mail {title!r}: {done}")
    say(f"setup: {len(CASES)} events and their mails")


def held(title):
    """The answer, the day and the changed days of the event on the server, or `None`."""
    events = Jmap().call("CalendarEvent/get", {"ids": None})["list"]
    event = next((event for event in events if event["uid"] == uid_of(title)), None)
    return event and (event["participants"]["a"].get("participationStatus"), event.get("recurrenceId"),
                      event.get("recurrenceOverrides"))


def answers():
    """The updates that asked the server to tell the organizer, oldest first."""
    found = re.findall(r'JMAP request body body=(\{.*"sendSchedulingMessages":true.*\})', evolution_log("dbus.log"))
    calls = (call for body in found for call in json.loads(body)["methodCalls"])
    return [arguments for method, arguments, _ in calls if method == "CalendarEvent/set"]


def answer(title):
    """Click the button of the mail. Return what is wrong, or `None`."""
    _, _, button = CASES[title]
    before, sent = held(title), len(answers())
    select_message(title)
    pick_calendar(CALENDAR)
    # A mail about a series can have the button "Decline all".
    do_action(wait_for(lambda: find(evolution(), None, button, showing=True) or
                       find(evolution(), None, f"{button} all", showing=True), f"the button {button!r}"))
    expected = {"One day": ("accepted", DAY, None), "Gone day": None, "Kept day": before, "Open series": None}[title]
    if expected == before:
        time.sleep(8)
    try:
        wait_for(lambda: held(title) == expected, f"{title}: {expected} on the server", timeout=15, seen=lambda: held(title))
    except ScenarioFailure as failure:
        return str(failure)
    # An answer can ask for the password of the mail account.
    dismiss_first_run_dialogs()
    screenshot(f"answered-{uid_of(title)}")
    new = answers()[sent:]
    say(f"{title}: {held(title)}, sent {new}")
    if title == "Open series":
        updates = [update for call in new for update in (call.get("update") or {}).values()]
        day = updates and updates[0].get(f"recurrenceOverrides/{DAY}")
        if not day or day.get("participants/a/participationStatus") != "declined" or day.get("title") != "Own title":
            return f"{title}: the changed day got no answer: {updates}"
    return None


def run():
    select_folder(ACCOUNT, "Inbox")
    failed = [wrong for wrong in map(answer, CASES) if wrong]
    if failed:
        raise ScenarioFailure("; ".join(failed))
    expect_no_errors()


main(setup, run)
