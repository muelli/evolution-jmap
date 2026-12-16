# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Showcase: the Vacation Responder page and the Delegates page."""

import pyatspi

import showcase
from scenario import (
    click_at,
    click_button,
    descendants,
    find,
    main,
    say,
    set_text,
    wait_for,
    window,
)

DELEGATE = "bob@example.com"


def setup():
    showcase.setup_demo()


def run():
    showcase.open_inbox(vertical=True)

    editor = showcase.open_account_page("Vacation Responder")
    box = wait_for(
        lambda: find(editor, "check box", "Send automatic replies"), "the vacation check box"
    )
    wait_for(lambda: box.getState().contains(pyatspi.STATE_SENSITIVE), "the page loaded")
    showcase.pause(1.5)
    showcase.shot("vacation")
    showcase.close_editor(editor)

    editor = showcase.open_account_page("Delegates")
    add = wait_for(lambda: find(editor, "push button", "Add…", showing=True), "Add button")
    wait_for(lambda: add.getState().contains(pyatspi.STATE_SENSITIVE), "the page loaded")
    click_at(add)
    dialog = wait_for(lambda: window("Add Delegate"), "the Add Delegate dialog")
    set_text(wait_for(lambda: find(dialog, "text"), "the principal entry"), DELEGATE)
    combos = list(descendants(dialog, "combo box"))
    for combo, row in zip(combos, (3, 1, 3)):
        combo.querySelection().selectChild(row)
    showcase.pause(1)
    click_button(dialog, "Add")
    wait_for(lambda: window("Add Delegate") is None, "the dialog closes")
    wait_for(lambda: find(editor, "table cell", prefix="Bob"), "the new delegate")
    showcase.pause(1.5)
    showcase.shot("delegates")
    say("delegates done")
    showcase.close_editor(editor)


main(setup, run, mock_args=showcase.MOCK_ARGS)
