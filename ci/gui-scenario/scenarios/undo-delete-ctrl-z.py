# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: Ctrl+Z undoes a pending collection delete while its info bar
shows, and does not move the keyboard focus.

Item 174: reuses `shared_delete.py`'s setup and its first delete step (as
`a11y-audit-undo-delete.py` does), then sends Ctrl+Z through `xtest.py`
instead of clicking the Undo button. `xtest.py`'s own docstring has why this
scenario does not use AT-SPI's `generateKeyboardEvent` for the chord.
"""

from scenario import (
    Jmap,
    ScenarioFailure,
    confirm,
    evolution,
    focused_node,
    info_bar,
    main,
    menu_item,
    say,
    screenshot,
    select_source,
    source_cell,
    wait_for,
)
from shared_delete import CALENDAR, MOCK_ARGS, SHARED_ACCOUNT, SHARED_NAME, setup
from xtest import XK_z, ctrl_key

DISPLAY = f"{SHARED_NAME}: {CALENDAR.collection}"
HEADLINE = f'{CALENDAR.label} "{DISPLAY}" is deleted.'


def _focus_key(node):
    """A `(name, role)` pair that identifies `node` well enough to tell
    whether the focused widget changed, or `None` for no focused widget."""
    if node is None:
        return None
    try:
        name = node.name or ""
    except Exception:  # noqa: BLE001
        name = ""
    try:
        role = node.getRoleName()
    except Exception:  # noqa: BLE001
        role = ""
    return (name, role)


def run():
    shared = Jmap(account_id=SHARED_ACCOUNT)
    collection_id = next(i for i, n in shared.names(CALENDAR.type_name).items() if n == CALENDAR.collection)

    select_source(DISPLAY)
    menu_item(CALENDAR.menu)
    confirm("Delete From Server", "before-info-bar")
    wait_for(lambda: info_bar(HEADLINE), f"the info bar {HEADLINE!r}")
    screenshot("info-bar-before-ctrl-z")
    before = _focus_key(focused_node(evolution()))
    say(f"focus before Ctrl+Z: {before}")

    ctrl_key(XK_z)

    wait_for(lambda: info_bar(HEADLINE) is None, "the info bar closed")
    wait_for(lambda: source_cell(DISPLAY), f"{DISPLAY!r} shown again in the source selector")
    screenshot("after-ctrl-z")

    if collection_id not in shared.names(CALENDAR.type_name):
        raise ScenarioFailure("Ctrl+Z did not keep the collection on the server")
    say("server: the collection is still there")

    after = _focus_key(focused_node(evolution()))
    say(f"focus after Ctrl+Z: {after}")
    if before != after:
        raise ScenarioFailure(f"Ctrl+Z moved the keyboard focus from {before} to {after}")
    say("Ctrl+Z kept the keyboard focus unchanged")


main(lambda: setup(CALENDAR), run, component="calendar", mock_args=MOCK_ARGS)
