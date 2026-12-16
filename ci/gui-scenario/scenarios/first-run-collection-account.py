# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a first run with File > New > Collection Account, defaults accepted.

The profile is empty, and the server signs in with a password only. It
publishes no OAuth 2.0 metadata. The scenario
does what a new user does in the wizard. It enters the address and the
server, and keeps each lookup on. It accepts each result that the wizard
selects. Then it checks the items of ci/gui-scenario/FIRST-RUN.md that
first_run.check_account() checks.

1. File > New > Collection Account. Type the address. Open "Advanced
   Options" and type the server. Keep each lookup on.
2. Click "Look Up". The JMAP password result is on.
3. Click Next and Finish.
4. Answer one password question, with "remember" on.
5. Do the checks of first_run.check_account().

With run.sh --live, the same steps run against a real server. The address
and the password are GUI_SCENARIO_USER and GUI_SCENARIO_PASSWORD. The server
must publish no OAuth 2.0 metadata. Stalwart publishes it, so the wizard
selects OAuth 2.0 there (see account-wizard-password-choice).
"""

from first_run import ADDRESS, MOCK_ARGS, answer_question, check_account, collection_wizard
from scenario import main, say

PASSWORD_RESULT = "JMAP account (password)"


def setup():
    say(f"setup: empty profile; the wizard makes an account for {ADDRESS}")


def run():
    collection_wizard(PASSWORD_RESULT)
    answer_question()
    check_account()


main(setup, run, mock_args=MOCK_ARGS)
