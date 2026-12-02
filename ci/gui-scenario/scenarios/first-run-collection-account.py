# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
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

import pyatspi

from first_run import ADDRESS, MOCK_ARGS, answer_question, check_account
from scenario import (
    JMAP_URL,
    ScenarioFailure,
    descendants,
    do_action,
    is_showing,
    main,
    menu_item,
    say,
    screenshot,
    set_text,
    wait_find,
    wait_for,
    window,
)

WIZARD = "New Collection Account"
PASSWORD_RESULT = "JMAP account (password)"
LOOKUPS = (
    "Look up for a CalDAV/CardDAV server",
    "Look up in SRV records",
    "Look up configuration with e-mail domain",
)


def setup():
    say(f"setup: empty profile; the wizard makes an account for {ADDRESS}")


def _checked(node):
    return node.getState().contains(pyatspi.STATE_CHECKED)


def _result_checked(table, prefix):
    """Return True if the check box of the result row that starts with `prefix` is on."""
    text = wait_find("table cell", prefix=prefix, root=table)
    return _checked(text.parent.getChildAtIndex(0))


def _wizard_steps():
    menu_item("File/New/Collection Account")
    wizard = wait_for(lambda: window(WIZARD), "the collection account wizard")

    details = wait_find("panel", "User details", root=wizard)
    # The Server field is in the closed expander, and comes first in the tree.
    server, address = list(descendants(details, "text"))[:2]
    set_text(address, ADDRESS)
    do_action(wait_find("toggle button", "Advanced Options", root=wizard))
    wait_for(lambda: is_showing(server), "the Server field")
    set_text(server, JMAP_URL)
    for lookup in LOOKUPS:
        if not _checked(wait_find("check box", lookup, root=wizard)):
            raise ScenarioFailure(f"the lookup {lookup!r} is off by default")
    screenshot("details")
    do_action(wait_find("button", "Look Up", root=wizard))
    found = wait_find("label", prefix="Found ", root=wizard, showing=True, timeout=120)
    say(f"the lookup says {found.name!r}")
    next_button = wait_find("button", "Next", root=wizard)
    wait_for(lambda: next_button.getState().contains(pyatspi.STATE_SENSITIVE), "Next sensitive")
    do_action(next_button)

    table = wait_find("tree table", root=wizard, showing=True)
    cells = descendants(table, "table cell")
    names = sorted({cell.name.splitlines()[0] for cell in cells if cell.name})
    screenshot("results")
    say(f"the results table shows {names}")
    if not _result_checked(table, PASSWORD_RESULT):
        raise ScenarioFailure(f"the result {PASSWORD_RESULT!r} is not on by default")

    do_action(next_button)
    do_action(wait_find("button", "Finish", root=wizard, showing=True))
    wait_for(lambda: window(WIZARD) is None, "the wizard to close")


def run():
    _wizard_steps()
    answer_question()
    check_account()


main(setup, run, mock_args=MOCK_ARGS)
