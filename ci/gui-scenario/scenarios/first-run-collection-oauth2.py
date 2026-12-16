# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a first run with File > New > Collection Account and OAuth 2.0.

The profile is empty. The server publishes OAuth 2.0 metadata and also
accepts a password, as Stalwart does. The scenario does what a new user
does in the wizard. It enters the address and the server, keeps each lookup
on, and accepts each result that the wizard selects. Then it checks the
items of ci/gui-scenario/FIRST-RUN.md that first_run.check_account() checks.

1. File > New > Collection Account. Type the address. Open "Advanced
   Options" and type the server. Keep each lookup on.
2. Click "Look Up". The OAuth 2.0 result is on, and the password result
   is off.
3. Click Next and Finish.
4. The mock approves the sign-in at once. No password question shows
   before the mail account, the address book and the calendar connect.
5. The collection has a `[JMAP OAuth2]` group, and the calendar connects
   with OAuth 2.0.
6. Do the checks of first_run.check_account().
"""

import time

from first_run import (
    ADDRESS,
    PASSWORD,
    check_account,
    collection,
    collection_wizard,
    question,
)
from scenario import ScenarioFailure, expect_log, main, say, screenshot, wait_for

OAUTH2_RESULT = "JMAP account (OAuth 2.0)"
PASSWORD_RESULT = "JMAP account (password)"
# The token endpoint of jmap-mockd --oauth2 gives this access token.
TOKEN = "mock-access-token"


def setup():
    say(f"setup: empty profile; the wizard makes an OAuth 2.0 account for {ADDRESS}")


def _no_question_until(condition, what):
    """Wait for `condition`, and fail if a password question shows first."""

    def check():
        if question() is not None:
            screenshot("password-question")
            raise ScenarioFailure(f"an OAuth 2.0 account asks for a password before {what}")
        return condition()

    return wait_for(check, what)


def run():
    collection_wizard(OAUTH2_RESULT, off=(PASSWORD_RESULT,))
    _, text = _no_question_until(collection, "the JMAP collection source")
    if "[JMAP OAuth2]" not in text:
        raise ScenarioFailure("the OAuth 2.0 collection has no [JMAP OAuth2] group")
    say("the collection has the [JMAP OAuth2] group")
    expect_log(
        r"backend connected collection=calendar .*uses_oauth2=true",
        "the calendar connected with OAuth 2.0",
        log="dbus.log",
    )
    time.sleep(3)
    if question() is not None:
        screenshot("password-question")
        raise ScenarioFailure("an OAuth 2.0 account asks for a password")
    say("no password question after the OAuth 2.0 sign-in")
    check_account()


main(
    setup,
    run,
    mock_args=("--oauth2", "--bearer", TOKEN, "--basic", f"{ADDRESS}:{PASSWORD}"),
)
