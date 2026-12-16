# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The steps of the mail assistant in a first run, for each path that opens it.

The scenarios first-run-mail-account and first-run-accounts-add open the
assistant through different menus. Then each calls add_mail_account():

1. Type the address on the Identity page and keep "Look up mail server
   details" on.
2. On Receiving Email, select `JMAP`. The page fills the server and the
   user name from the address. Enter the server and the port of the test
   server and clear TLS (the test server is on the loopback address).
3. Click Next until the assistant closes.
"""

import time

import pyatspi

from first_run import ADDRESS
from scenario import (
    MOCK_PORT,
    ScenarioFailure,
    descendants,
    do_action,
    find,
    is_showing,
    say,
    screenshot,
    set_text,
    text_of,
    wait_find,
    wait_for,
    window,
)


def _page(assistant, title):
    """Wait for the showing page `title` of the assistant and return it."""

    def showing_page():
        for page in descendants(assistant, "scroll pane", max_depth=1):
            if page.name == title and is_showing(page):
                return page
        return None

    return wait_for(showing_page, f"the assistant page {title!r}")


def _next(assistant):
    button = wait_find("button", "Next", root=assistant, showing=True)
    wait_for(lambda: button.getState().contains(pyatspi.STATE_SENSITIVE), "Next sensitive")
    do_action(button)


def _field(page, label):
    """Return the text field just after the label `label` on `page`."""
    for node in descendants(page, "label"):
        if node.name == label and is_showing(node):
            relations = node.getRelationSet()
            for relation in relations:
                if relation.getRelationType() == pyatspi.RELATION_LABEL_FOR:
                    return relation.getTarget(0)
    raise ScenarioFailure(f"no field labelled {label!r}")


def add_mail_account(open_assistant):
    """Call `open_assistant` to open the mail assistant, then do its steps.

    Type the address, select `JMAP`, enter the server, and accept each other
    default until the assistant closes.
    """
    open_assistant()
    assistant = wait_for(lambda: window("Welcome"), "the mail assistant")
    _next(assistant)

    identity = _page(assistant, "Identity")
    lookup = wait_find("check box", prefix="Look up mail server details", root=identity)
    if not lookup.getState().contains(pyatspi.STATE_CHECKED):
        raise ScenarioFailure("the lookup of the mail server is off by default")
    address = [field for field in descendants(identity, "text") if is_showing(field)][0]
    set_text(address, ADDRESS)
    screenshot("identity")
    _next(assistant)

    receiving = _page(assistant, "Receiving Email")
    combo = [box for box in descendants(receiving, "combo box") if is_showing(box)][0]
    say(f"the lookup offers the server type {combo.name!r}")
    types = [item.name for item in descendants(combo, "menu item")]
    combo.querySelection().selectChild(types.index("JMAP"))
    server = _field(receiving, "Server:")
    wait_for(lambda: is_showing(server), "the JMAP server fields")
    user = _field(receiving, "Username:")
    if text_of(user) != ADDRESS:
        raise ScenarioFailure(f"the user name default is {text_of(user)!r}, not {ADDRESS!r}")
    # The mock, or the relay of run.sh --live, listens on the loopback address.
    set_text(server, "127.0.0.1")
    set_text(_field(receiving, "Port:"), MOCK_PORT)
    secure = wait_find("check box", "Use a secure connection (TLS)", root=receiving, showing=True)
    if secure.getState().contains(pyatspi.STATE_CHECKED):
        do_action(secure)
    screenshot("receiving-jmap")

    # Accept each later page as it is, as a user who clicks Next does.
    pages = []
    while True:
        button = wait_find("button", "Next", root=assistant)
        apply = find(assistant, "button", "Apply")
        current = [p.name for p in descendants(assistant, "scroll pane", max_depth=1) if is_showing(p)]
        pages.extend(name for name in current if name not in pages)
        if apply is not None and is_showing(apply):
            screenshot("done")
            do_action(apply)
            break
        if len(pages) > 12:
            raise ScenarioFailure(f"the assistant does not end; pages {pages}")
        _next(assistant)
        time.sleep(0.5)
    say(f"the assistant showed the pages {pages}")
    wait_for(lambda: window("Done") is None and window("Account Summary") is None, "the assistant to close")
