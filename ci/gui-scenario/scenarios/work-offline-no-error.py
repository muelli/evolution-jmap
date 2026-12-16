# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a flag change after File > Work Offline shows no error.

Evolution marks a selected message read after the mark-seen timeout. Camel
then stores the change in a job ("Storing changes in folder ...") after the
store-changes interval of the account. When the store is offline, the job
has no connection. The provider reported "not connected to the JMAP
server", and Evolution showed it as an "Error while ..." info bar. The
change must wait in the offline queue instead.

The write after File > Work Online is not checked here: its timing
against the new connection varies. `jmap-mail/tests/synchronize.rs` checks
that the waiting change reaches the server on the next synchronisation.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    expect_no_errors,
    info_bar,
    info_bar_texts,
    main,
    menu_item,
    say,
    screenshot,
    select_folder,
    select_message,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
SUBJECT = "Second message"
# The mark-seen timeout (1.5 s) plus the store-changes interval (3 s), with
# a margin for the job and its info bar.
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
    time.sleep(SETTLE_SECONDS)
    screenshot("01-offline-after-mark-seen")
    bar = info_bar("Error while")
    if bar is not None:
        raise ScenarioFailure("an error info bar shows: " + " ".join(info_bar_texts(bar)))
    if "$seen" in server.keywords_of(SUBJECT):
        raise ScenarioFailure(f"{SUBJECT!r} was marked read on the server while offline")
    say(f"offline: {SUBJECT!r} marked read locally, no error info bar, no write sent")

    expect_no_errors()


main(setup, run)
