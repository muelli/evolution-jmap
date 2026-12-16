# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Showcase: the Sieve editor with highlighting, and completion while typing."""

import pyatspi

import showcase
from scenario import descendants, find, main, say, text_of, wait_for

SCRIPT = "garden-rules"
RIGHT = 0xFF53
END = 0xFF57
DOWN = 0xFF54
BACKSPACE = 0xFF08

NEW_RULE_START = "\n# Flag mail from the nursery\nif hea"
NEW_RULE_MIDDLE = ' :is "from" "orders@example.org" {\n    addflag "\\\\Flagged";\n'
NEW_RULE_END = "}\n"


def setup():
    showcase.setup_demo()


def editor_view(editor):
    """Return the text view that holds the Sieve script."""
    for node in descendants(editor, "text"):
        try:
            if "fileinto" in text_of(node):
                return node
        except Exception:  # noqa: BLE001
            continue
    return None


def run():
    showcase.open_inbox(vertical=True)
    editor = showcase.open_account_page("Server Filters")
    add = wait_for(lambda: find(editor, "push button", "Add…", showing=True), "the page")
    wait_for(lambda: add.getState().contains(pyatspi.STATE_SENSITIVE), "the page loaded")
    cell = wait_for(lambda: find(editor, "table cell", SCRIPT), "the script in the list")
    cell.queryComponent().grabFocus()
    view = wait_for(lambda: editor_view(editor), "the script text")
    showcase.pause(1.5)
    showcase.shot("sieve-editor")

    with showcase.Recorder("sieve-completion") as recording:
        showcase.pause(1.5)
        showcase.point_and_click(cell)
        showcase.pause(0.6)
        showcase.point_and_click(view)
        showcase.move_pointer(1240, 560)
        for _ in range(40):
            showcase.press(DOWN)
        showcase.press(END)
        showcase.pause(0.8)
        showcase.type_slowly(NEW_RULE_START)
        showcase.pause(2.2)
        showcase.shot("sieve-completion")
        showcase.press(RIGHT)
        showcase.pause(0.8)
        showcase.type_slowly(NEW_RULE_MIDDLE, delay=0.06)
        for _ in range(4):
            showcase.press(BACKSPACE)
        showcase.type_slowly(NEW_RULE_END, delay=0.06)
        showcase.pause(2.5)
    say(f"script now: {text_of(view)!r}")
    showcase.close_editor(editor)


main(setup, run, mock_args=showcase.MOCK_ARGS)
