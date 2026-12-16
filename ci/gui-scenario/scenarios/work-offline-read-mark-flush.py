# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a read mark made offline reaches the server after Work Online.

The user goes offline, marks a message read, opens a different folder,
opens the Inbox again and then selects File > Work Online. The read mark
waits on the summary row and must reach the server after Work Online.

The scenario uses Message > Mark As > Read, not the mark-seen timeout.
Offline, Evolution marks a message seen only after it shows the body, and
the body may not be in the cache yet. Then no change waits at all.

Here Camel's reconnect flush sends the change. Camel skips that flush when
the store is already connecting; this scenario cannot make that happen.
`jmap-mail/tests/synchronize.rs` checks that the refresh sends the change
in that case.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    expect_no_errors,
    main,
    menu_item,
    message_status_name,
    say,
    screenshot,
    select_folder,
    select_message,
    wait_for,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
SUBJECT = "Second message"
# The store-changes interval (3 s), with a margin for the job.
SETTLE_SECONDS = 8


def setup():
    write_standalone_mail_account(ACCOUNT)
    say("setup: account source written")


def run():
    server = Jmap()
    if "$seen" in server.keywords_of(SUBJECT):
        raise ScenarioFailure(f"{SUBJECT!r} must start unread")

    select_folder(ACCOUNT, "Inbox")
    menu_item("File/Work Offline")
    say("menu: File > Work Offline")

    select_message(SUBJECT)
    menu_item("Message/Mark As/Read")
    say("menu: Message > Mark As > Read, while offline")
    wait_for(lambda: message_status_name(SUBJECT) == "Seen", f"{SUBJECT!r} row shows Seen")
    time.sleep(SETTLE_SECONDS)
    if "$seen" in server.keywords_of(SUBJECT):
        raise ScenarioFailure(f"{SUBJECT!r} was marked read on the server while offline")
    say(f"offline: {SUBJECT!r} marked read locally, no write sent")

    select_folder(ACCOUNT, "Drafts")
    say("offline: left the Inbox for Drafts")
    select_folder(ACCOUNT, "Inbox")
    say("offline: opened the Inbox again")
    screenshot("01-offline-read-mark-waits")

    menu_item("File/Work Online")
    say("menu: File > Work Online")
    wait_for(lambda: "$seen" in server.keywords_of(SUBJECT), f"{SUBJECT!r} read on the server")
    say("server: $seen set after Work Online")
    screenshot("02-flushed-online")

    expect_no_errors()


main(setup, run)
