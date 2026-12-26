# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: send from an address that no identity of the server covers.

1. Send. The dialog tells that the server lists no identity for the address,
   and offers the identity of Alice. Cancel. The server gets no submission and
   no message, and the composer stays open.
2. Send again and choose Alice. The envelope sender is Alice. The From header
   stays as it was. The composer closes.

The mock refuses an envelope sender that is not the address of the identity,
as Stalwart does.
"""

from scenario import Jmap, expect_no_errors, main, menu_item, say, screenshot, wait_for, window
from send_identity import (
    SEND,
    answer,
    compose,
    connect_transport,
    expect_sent_as_mallory,
    expect_unsent,
    question,
    setup,
)

SUBJECT = "From another address"


def run():
    server = Jmap()
    title = compose(SUBJECT)

    menu_item("File/Send", title)
    answer(question("choose-an-identity"), "Cancel")
    expect_unsent(server, title)
    say("Cancel: the server got nothing, and the composer stays open")
    screenshot("composer-after-cancel")

    menu_item("File/Send", title)
    answer(question("choose-an-identity-again"), SEND)
    connect_transport()
    submission = wait_for(lambda: (server.submissions() or [None])[0], "a submission")
    expect_sent_as_mallory(server, title, submission)
    wait_for(lambda: window(title) is None, "the composer closes")
    expect_no_errors()


main(setup, run, mock_args=("--submission-checks-mail-from",))
