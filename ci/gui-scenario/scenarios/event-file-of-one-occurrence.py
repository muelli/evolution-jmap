# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user attaches a file to one occurrence of a series.

- The series has one file. The user opens today's occurrence, attaches a second
  file, and saves with "This Instance Only".
- The server must have the new file in the override of today, and the series must
  keep its own file only.
- After a restart, the editor of the occurrence shows both files. The editor of the
  next occurrence shows only the file of the series.
"""

import os
import time

from scenario import (
    ARTIFACTS,
    Jmap,
    ScenarioFailure,
    click_at,
    click_button,
    confirm,
    descendants,
    double_click,
    expect_no_errors,
    main,
    menu_item,
    pyatspi,
    restart_evolution,
    say,
    screenshot,
    text_of,
    wait_find,
    wait_for,
    window,
    write_collection_account,
)

TITLE = "Daily numbers"
EDITOR = "Appointment"
TODAY = time.strftime("%Y-%m-%dT10:00:00")
YESTERDAY = time.strftime("%Y-%m-%dT10:00:00", time.localtime(time.time() - 86400))
SERIES_FILE = "series.txt"
OWN_FILE = "today.txt"
OWN_PATH = os.path.join(ARTIFACTS, OWN_FILE)
OWN_CONTENT = b"numbers of today"
BLOB_CAPABILITY = "urn:ietf:params:jmap:blob"


def setup():
    write_collection_account()
    with open(OWN_PATH, "wb") as own:
        own.write(OWN_CONTENT)
    jmap = Jmap()
    upload = {"b": {"type": "text/plain", "data": [{"data:asText": "numbers of all days"}]}}
    created = jmap.call("Blob/upload", {"create": upload}, extra_using=(BLOB_CAPABILITY,))
    jmap.create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "event-file-of-one-occurrence",
            "calendarIds": {"CAL1": True},
            "title": TITLE,
            "start": YESTERDAY,
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 3},
            "links": {
                "s1": {
                    "@type": "Link",
                    "rel": "enclosure",
                    "blobId": created["created"]["b"]["id"],
                    "contentType": "text/plain",
                    "title": SERIES_FILE,
                }
            },
        },
    )
    say("setup: account and a series with one file created")


def server_event(jmap):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if len(ids) != 1:
        raise ScenarioFailure(f"the server has {len(ids)} events, not 1")
    return jmap.get("CalendarEvent", ids[0])


def file_names(links):
    return sorted(link.get("title") for link in (links or {}).values())


def open_occurrence(name=f"Summary is {TITLE}."):
    double_click(
        wait_find("Calendar Event", prefix=f"Calendar Event: {name}", showing=True, timeout=90)
    )
    return wait_for(lambda: window(EDITOR), f"the editor {EDITOR!r}")


def open_attachments_page(editor):
    tab = wait_find("page tab", "Attachments", root=editor)
    tab.parent.querySelection().selectChild(tab.getIndexInParent())


def shown_files(editor):
    """Return the names of the attachments that the editor shows."""
    names = {(node.name or "").split("\n")[0] for node in descendants(editor)}
    return sorted(
        file for file in (SERIES_FILE, OWN_FILE) if any(name.startswith(file) for name in names)
    )


def attach(editor, path):
    """Attach the file `path` in the attachments page of `editor`.

    A real click opens the dialog: key events deadlock with a file dialog that
    runs inside an AT-SPI action call.
    """
    click_at(wait_find("button", "Add", root=editor, showing=True))
    dialog = wait_for(lambda: window("Add Attachment"), "the file dialog")
    time.sleep(1)
    # A "/" opens the location field of the dialog.
    pyatspi.Registry.generateKeyboardEvent(0, "/", pyatspi.KEY_STRING)
    location = wait_find("text", root=dialog, showing=True)
    location.queryEditableText().setTextContents(path)
    wait_for(lambda: text_of(location) == path, "the path in the file dialog")
    screenshot("file-dialog")
    click_button(dialog, "Attach")
    wait_for(lambda: window("Add Attachment") is None, "the file dialog closed")


def save_this_instance(editor, label):
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    # "This Instance Only" is the first choice of the dialog, and it is active.
    confirm("OK", label)
    wait_for(lambda: window(EDITOR) is None, "the editor closed")


def run():
    jmap = Jmap()
    editor = open_occurrence()
    open_attachments_page(editor)
    wait_for(lambda: shown_files(editor) == [SERIES_FILE], "the file of the series in the editor")
    attach(editor, OWN_PATH)
    wait_for(lambda: len(shown_files(editor)) == 2, "both files in the editor")
    screenshot("both-files")
    save_this_instance(editor, "which-instances")

    def own_links():
        """Return the links that the override of today adds."""
        override = (server_event(jmap).get("recurrenceOverrides") or {}).get(TODAY) or {}
        own = [v for name, v in override.items() if name.startswith("links/") and v]
        return own or None

    links = wait_for(own_links, "the file of today on the server")
    if [link.get("title") for link in links] != [OWN_FILE]:
        raise ScenarioFailure(f"the override of today has {links!r}")
    if jmap.download(links[0]["blobId"]) != OWN_CONTENT:
        raise ScenarioFailure("the file of today has other content")
    event = server_event(jmap)
    if file_names(event.get("links")) != [SERIES_FILE]:
        raise ScenarioFailure(f"the series has {event.get('links')!r}")
    if list(event["recurrenceOverrides"]) != [TODAY]:
        raise ScenarioFailure(f"other occurrences changed: {event['recurrenceOverrides']!r}")
    say(f"server: {OWN_FILE} is in the occurrence only, {SERIES_FILE} in the series")

    restart_evolution(component="calendar")
    editor = open_occurrence()
    open_attachments_page(editor)
    wait_for(lambda: len(shown_files(editor)) == 2, "both files after the restart")
    screenshot("both-files-after-restart")
    menu_item("File/Close", EDITOR)
    wait_for(lambda: window(EDITOR) is None, "the editor closed")
    say("the editor shows both files after a restart")

    menu_item("View/Next")
    # The changed occurrence of today has no recurrences in its name.
    editor = open_occurrence(f"Summary is {TITLE}.  It has recurrences.")
    open_attachments_page(editor)
    wait_for(lambda: shown_files(editor) == [SERIES_FILE], "one file in the occurrence of tomorrow")
    screenshot("tomorrow")
    say("the editor of the next occurrence shows only the file of the series")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="calendar")
