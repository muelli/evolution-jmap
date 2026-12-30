# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the user attaches a second file with the name of a file that is there.

- The event has one file. The user opens it, attaches a different file with the
  same name, and saves.
- The server must have both files, each with its own content.
- After a restart, the editor shows two files. A change of the title must keep both.
"""

import os
import time

from scenario import (
    ARTIFACTS,
    Jmap,
    ScenarioFailure,
    attach_file,
    click_at,
    descendants,
    double_click,
    expect_no_errors,
    main,
    open_attachments_page,
    restart_evolution,
    say,
    screenshot,
    text_field,
    wait_find,
    wait_for,
    window,
    write_collection_account,
)

TITLE = "Budget meeting"
NEW_TITLE = "Budget review"
EDITOR = "Appointment"
FILE = "numbers.txt"
NEW_PATH = os.path.join(ARTIFACTS, FILE)
OLD_CONTENT = b"numbers of last year"
NEW_CONTENT = b"numbers of this year"
BLOB_CAPABILITY = "urn:ietf:params:jmap:blob"


def setup():
    write_collection_account()
    with open(NEW_PATH, "wb") as new:
        new.write(NEW_CONTENT)
    jmap = Jmap()
    upload = {"b": {"type": "text/plain", "data": [{"data:asText": OLD_CONTENT.decode()}]}}
    created = jmap.call("Blob/upload", {"create": upload}, extra_using=(BLOB_CAPABILITY,))
    jmap.create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "event-second-file-same-name",
            "calendarIds": {"CAL1": True},
            "title": TITLE,
            "start": time.strftime("%Y-%m-%dT10:00:00"),
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
            "links": {
                "f1": {
                    "@type": "Link",
                    "rel": "enclosure",
                    "blobId": created["created"]["b"]["id"],
                    "contentType": "text/plain",
                    "title": FILE,
                }
            },
        },
    )
    say("setup: account and an event with one file created")


def server_event(jmap):
    ids = jmap.call("CalendarEvent/query", {})["ids"]
    if len(ids) != 1:
        raise ScenarioFailure(f"the server has {len(ids)} events, not 1")
    return jmap.get("CalendarEvent", ids[0])


def open_event(title):
    name = f"Calendar Event: Summary is {title}."
    double_click(wait_find("Calendar Event", prefix=name, showing=True, timeout=90))
    editor = wait_for(lambda: window(EDITOR), f"the editor {EDITOR!r}")
    return editor


def shown_files(editor):
    """Return the names of the attachments that the editor shows."""
    names = {(node.name or "").split("\n")[0] for node in descendants(editor)}
    return sorted(name for name in names if name.startswith("numbers") and ".txt" in name)


def save(editor):
    click_at(wait_find("button", "Save and Close", root=editor, showing=True))
    wait_for(lambda: window(EDITOR) is None, "the editor closed")


def expect_both_files(jmap):
    links = list((server_event(jmap).get("links") or {}).values())
    files = sorted((link.get("title"), jmap.download(link["blobId"])) for link in links)
    if files != [(FILE, OLD_CONTENT), (FILE, NEW_CONTENT)]:
        raise ScenarioFailure(f"the server has the files {files!r}")


def run():
    jmap = Jmap()
    editor = open_event(TITLE)
    open_attachments_page(editor)
    wait_for(lambda: len(shown_files(editor)) == 1, "the file in the editor")
    attach_file(editor, NEW_PATH)
    screenshot("both-files")
    save(editor)
    wait_for(lambda: len(server_event(jmap).get("links") or {}) == 2, "two files on the server")
    expect_both_files(jmap)
    say("server: both files, each with its own content")

    restart_evolution(component="calendar")
    editor = open_event(TITLE)
    open_attachments_page(editor)
    names = wait_for(
        lambda: len(shown_files(editor)) == 2 and shown_files(editor), "both files after a restart"
    )
    screenshot("both-files-after-restart")
    say(f"the editor shows {names!r}")
    wait_for(lambda: text_field(editor, TITLE), "the title field").queryEditableText(
    ).setTextContents(NEW_TITLE)
    save(editor)
    wait_for(lambda: server_event(jmap)["title"] == NEW_TITLE, "the new title on the server")
    expect_both_files(jmap)
    say("server: a change of the title keeps both files")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(setup, run, component="calendar")
