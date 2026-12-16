# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a first run with Edit > Accounts > Add > Mail Account, defaults accepted.

The profile is empty. Edit > Accounts opens the window "Evolution Accounts".
Its Add button gives a menu, and "Mail Account" opens the mail assistant.

1. Edit > Accounts, then Add > Mail Account.
2. Do the steps of mail_assistant.py and answer the password question.
3. The window "Evolution Accounts" lists the new account. Close it.
4. Do the checks of first_run.py (ci/gui-scenario/FIRST-RUN.md).

With run.sh --live, the same steps run against a real server.
"""

import time

import pyatspi

from first_run import (
    ADDRESS,
    MOCK_ARGS,
    account_name,
    answer_question,
    check_account,
    collection,
)
from mail_assistant import add_mail_account
from scenario import (
    ScenarioFailure,
    click_button,
    descendants,
    do_action,
    main,
    menu_item,
    say,
    screenshot,
    wait_find,
    wait_for,
    window,
)

ACCOUNTS = "Evolution Accounts"


def setup():
    say(f"setup: empty profile; Edit > Accounts makes an account for {ADDRESS}")


def _open_assistant():
    menu_item("Edit/Accounts")
    accounts = wait_for(lambda: window(ACCOUNTS), "the accounts window")
    screenshot("accounts-empty")
    do_action(wait_find(None, "Add", root=accounts, showing=True))
    # The menu of Add is not in the AT-SPI tree. It has the keyboard focus, so
    # its mnemonic "M" selects "Mail Account".
    time.sleep(1)
    screenshot("accounts-add-menu")
    pyatspi.Registry.generateKeyboardEvent(0, "m", pyatspi.KEY_STRING)
    say("Edit > Accounts > Add > Mail Account")


def _name_of_account(uid):
    """Return the name of the mail account of the collection `uid`, or None."""
    try:
        return account_name(uid)
    except IndexError:
        return None


def _expect_listed():
    accounts = window(ACCOUNTS)
    if accounts is None:
        raise ScenarioFailure("the accounts window closed with the assistant")
    uid, _ = wait_for(collection, "the JMAP collection source")
    account = wait_for(lambda: _name_of_account(uid), "the mail account of the collection")

    def listed():
        return [c for c in descendants(accounts, "table cell") if c.name == account]

    wait_for(listed, f"the account {account!r} in the accounts window")
    screenshot("accounts-listed")
    say(f"the accounts window lists {account!r}")
    click_button(accounts, "Close")
    wait_for(lambda: window(ACCOUNTS) is None, "the accounts window closes")


def run():
    add_mail_account(_open_assistant)
    answer_question()
    _expect_listed()
    check_account()


main(setup, run, mock_args=MOCK_ARGS)
