# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a first run with File > New > Mail Account, defaults accepted.

The profile is empty. The scenario does what docs/USER-GUIDE.md tells a
Stalwart user to do: start a new mail account, select the account type
`JMAP`, and enter the server. It changes only the values that the guide
names and accepts each other default. Then it checks the items of
ci/gui-scenario/FIRST-RUN.md that this path can check.

1. File > New > Mail Account. Then do the steps of mail_assistant.py:
   type the address, select `JMAP`, enter the server, and click Next
   until the assistant closes.
2. Answer one password question, with "remember" on.
3. The collection has the backend `jmap`. The mail account and the
   transport have the backend `jmap` and the method of the collection.
   The address book and the calendar have the backend `jmap`.
4. The Inbox shows, and the first message opens.
5. The address book and the calendar connect. A new contact and a new
   event save, and the server has them.
6. After a restart, Evolution asks no question and the Inbox loads again.
7. No log has a refused sign-in, an error or a warning of evolution-jmap.

With run.sh --live, the same steps run against a real server. The address
and the password are GUI_SCENARIO_USER and GUI_SCENARIO_PASSWORD.
"""

from first_run import ADDRESS, MOCK_ARGS, answer_question, check_account
from mail_assistant import add_mail_account
from scenario import main, menu_item, say


def setup():
    say(f"setup: empty profile; the assistant makes an account for {ADDRESS}")


def run():
    add_mail_account(lambda: menu_item("File/New/Mail Account"))
    answer_question()
    check_account()


main(setup, run, mock_args=MOCK_ARGS)
