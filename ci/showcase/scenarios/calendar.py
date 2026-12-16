# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Showcase: the calendar in the work week view and the month view."""

import subprocess

import showcase
from scenario import main, menu_item, say, wait_find


def setup():
    showcase.setup_demo()


def run():
    for schema, key, value in (
        ("org.gnome.evolution.shell", "folder-bar-width", "270"),
        ("org.gnome.evolution.calendar", "show-tag-vpane", "false"),
    ):
        subprocess.run(["gsettings", "set", schema, key, value], check=False)
    showcase.settle_first_run(6)
    menu_item("View/Current View/Work Week View")
    wait_find("Calendar Event", prefix="Calendar Event: Summary is Team lunch", showing=True, timeout=90)
    showcase.pause(3)
    showcase.shot("calendar-week")
    menu_item("View/Current View/Month View")
    showcase.pause(3)
    showcase.shot("calendar-month")
    say("calendar done")


main(setup, run, component="calendar", mock_args=showcase.MOCK_ARGS)
