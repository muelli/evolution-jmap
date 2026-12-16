# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Showcase: Snooze in the context menu of the message list."""

import showcase
from scenario import (
    find,
    folder_cell,
    main,
    say,
    wait_for,
)

SUBJECT = "Quarterly numbers are ready"


def setup():
    showcase.setup_demo(shared=False)


def run():
    showcase.open_inbox(vertical=True)
    showcase.click_message(showcase.INBOX.index("Delivery window: Tuesday 8 to 10"))
    showcase.pause(1.5)
    with showcase.Recorder("snooze") as recording:
        showcase.pause(1.0)
        showcase.click_message(showcase.INBOX.index(SUBJECT))
        showcase.press(showcase.MENU_KEY)
        submenu = wait_for(lambda: find(showcase.scenario.evolution(), "menu", "Snooze"), "Snooze")
        showcase.point_and_click(submenu)
        showcase.pause(1.5)
        showcase.shot("snooze-menu")
        item = wait_for(lambda: find(submenu, "menu item", "For One Hour"), "For One Hour")
        showcase.point_and_click(item)
        wait_for(lambda: folder_cell(showcase.ACCOUNT, "Snoozed"), "the Snoozed folder")
        wait_for(lambda: showcase.unread_count() is not None, "the folder tree")
        showcase.pause(2.0)
        for _ in range(3):
            showcase.point_and_click(folder_cell(showcase.ACCOUNT, "Snoozed"))
            showcase.pause(1.0)
            if showcase.scenario._title_shows("Snoozed"):
                break
        showcase.pause(3.0)
    showcase.shot("snooze-folder")
    say("snooze done")


# No shared account: with one, the new Snoozed folder takes the selection away from the inbox.
main(setup, run, mock_args=("--max-delayed-send", "86400", "--snooze-extension"))
