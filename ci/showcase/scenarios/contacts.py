# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Showcase: the address book with contact photos."""

import pyatspi

import showcase
from scenario import descendants, evolution, is_showing, main, menu_item, say, wait_find, wait_for


def setup():
    showcase.setup_demo()


def account_book():
    cells = [
        cell
        for cell in descendants(evolution(), "table cell")
        if cell.name == "Personal" and is_showing(cell)
    ]
    return cells[-1] if len(cells) > 1 else None


def run():
    subprocess_quiet()
    showcase.settle_first_run(6)
    wait_for(account_book, "the address book of the account").queryComponent().grabFocus()
    showcase.pause(3)
    item = wait_find("label", "Carol Cedar", showing=True, timeout=90)
    showcase.point_and_click(item)
    showcase.pause(3)
    showcase.shot("contacts")
    say("contacts done")


def subprocess_quiet():
    import subprocess

    for schema, key, value in (
        ("org.gnome.evolution.shell", "folder-bar-width", "270"),
        ("org.gnome.evolution.addressbook", "layout", "1"),
        ("org.gnome.evolution.addressbook", "hpane-position", "400"),
    ):
        subprocess.run(["gsettings", "set", schema, key, value], check=False)


main(setup, run, component="addressbook", mock_args=showcase.MOCK_ARGS)
