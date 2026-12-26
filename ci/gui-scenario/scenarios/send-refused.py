# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the server refuses the sender, and Evolution shows its words.

Send from an address that no identity covers and choose the identity of Alice.
The mock refuses each envelope sender as `forbiddenMailFrom`. The dialog of
Evolution must show the type and the description of that error. After Continue
Editing, the composer is open, and no copy of the message is on the server.
"""

from scenario import (
    Jmap,
    ScenarioFailure,
    click_button,
    descendants,
    evolution,
    main,
    menu_item,
    say,
    screenshot,
    wait_for,
)
from send_identity import (
    SEND,
    answer,
    compose,
    connect_transport,
    expect_unsent,
    question,
    setup,
)

SUBJECT = "Refused by the policy"
REPLY = "550 5.7.1 Sender address refused by the policy."


def refusal():
    """Return the dialog of Evolution with the reply of the server and its text, or None."""
    for dialog in descendants(evolution(), "dialog", max_depth=2):
        for label in descendants(dialog, "label"):
            if REPLY in (label.name or ""):
                return dialog, label.name
    return None


def run():
    server = Jmap()
    title = compose(SUBJECT)
    menu_item("File/Send", title)
    answer(question("choose-an-identity"), SEND)
    connect_transport()
    dialog, text = wait_for(refusal, "the dialog with the refusal")
    say(f"refusal: {text!r}")
    screenshot("refusal")
    if "forbiddenMailFrom" not in text or f"Server rejected MAIL-FROM: {REPLY}" not in text:
        raise ScenarioFailure(f"not the words of the server: {text!r}")
    click_button(dialog, "Continue Editing")
    expect_unsent(server, title)
    say("the composer stays open, and no copy of the message stays on the server")


main(setup, run, mock_args=("--reject-mail-from", REPLY))
