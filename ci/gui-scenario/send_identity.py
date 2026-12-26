# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The question for an identity when no identity covers the From address.

The scenarios send-other-identity, send-refused and send-later use this. The
account sends as Mallory. The mock has only an identity for Alice.
"""

from scenario import (
    ScenarioFailure,
    authentication_request,
    click_button,
    descendants,
    dismiss_first_run_dialogs,
    find,
    labelled_field,
    menu_item,
    pyatspi,
    say,
    screenshot,
    select_folder,
    set_text,
    wait_for,
    window,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
ALICE = "alice@example.com"
ALICE_ROW = f"Alice <{ALICE}>"
MALLORY = "mallory@example.com"
RECIPIENT = "bob@example.com"
DIALOG = "Choose an Identity"
SEND = "Try to Send"


def setup():
    write_standalone_mail_account(ACCOUNT, identity=("Mallory", MALLORY))
    say("setup: an account with an address the server has no identity for")


def compose(subject):
    """Open a composer, fill To and Subject, and return its window title."""
    select_folder(ACCOUNT, "Inbox")
    menu_item("File/New/Mail Message")
    composer = wait_for(lambda: window("Compose Message"), "the composer window")
    set_text(wait_for(lambda: find(composer, "text", "To:"), "the To field"), RECIPIENT)
    set_text(wait_for(lambda: labelled_field(composer, "Subject:"), "the Subject field"), subject)
    wait_for(lambda: window(subject), f"the composer title shows {subject!r}")
    return subject


def question(shot):
    """Wait for the dialog with its choices, check its text, and return it."""
    dialog = wait_for(lambda: window(DIALOG), "the dialog")
    wait_for(
        lambda: find(dialog, None, SEND).getState().contains(pyatspi.STATE_SENSITIVE),
        f"{SEND!r} sensitive (the identities are there)",
    )
    # The headline has the role of a status bar, for screen readers.
    text = " ".join(node.name or "" for node in descendants(dialog))
    for part in (
        f"The server lists no identity for {MALLORY}.",
        f"still says that it is from {MALLORY}",
        "Delivery failure reports go to the address of the chosen identity",
    ):
        if part not in text:
            raise ScenarioFailure(f"the dialog does not say {part!r}: {text!r}")
    if find(dialog, None, ALICE_ROW) is None:
        raise ScenarioFailure(f"the dialog does not offer {ALICE_ROW!r}")
    say("the dialog names the From address and offers the identity of Alice")
    screenshot(shot)
    return dialog


def answer(dialog, button):
    """Click `button` in the dialog and wait until the dialog closes."""
    click_button(dialog, button)
    wait_for(lambda: window(DIALOG) is None, "the dialog closes")


def connect_transport():
    """Answer the password question of the first Send. The mock needs no password."""
    wait_for(authentication_request, "the password question of the transport")
    dismiss_first_run_dialogs()
    wait_for(lambda: authentication_request() is None, "the password question closes")


def expect_unsent(server, title):
    """Check that the server got nothing and that the composer is ready for a new try."""
    if server.submissions():
        raise ScenarioFailure(f"the server got a submission: {server.submissions()}")
    if title in server.emails():
        raise ScenarioFailure(f"the server has the message {title!r}")
    composer = window(title)
    if composer is None:
        raise ScenarioFailure("the composer closed")
    wait_for(
        lambda: find(composer, "text", "To:").getState().contains(pyatspi.STATE_SENSITIVE),
        "the To field unlocked",
    )


def expect_sent_as_mallory(server, title, submission):
    """Check that Alice is the envelope sender only, and that From stays Mallory."""
    identity = server.identities()[ALICE]["id"]
    if submission["identityId"] != identity:
        raise ScenarioFailure(f"the submission uses identity {submission['identityId']}")
    sender = submission["envelope"]["mailFrom"]["email"]
    if sender != ALICE:
        raise ScenarioFailure(f"the envelope sender is {sender}, not {ALICE}")
    email = server.get("Email", submission["emailId"], ["blobId", "from", "subject"])
    if email["subject"] != title:
        raise ScenarioFailure(f"the submission is for {email['subject']!r}")
    if [address["email"] for address in email["from"]] != [MALLORY]:
        raise ScenarioFailure(f"the From header changed: {email['from']}")
    if b"x-jmap-identity" in server.download(email["blobId"]).lower():
        raise ScenarioFailure("the choice of the user is in the message on the server")
    say(f"server: envelope sender {ALICE}, From {MALLORY}")
