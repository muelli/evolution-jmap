# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Showcase: File > Send Later in the composer, then the message in Sent."""

import pyatspi

import showcase
from scenario import (
    descendants,
    find,
    is_showing,
    labelled_field,
    main,
    menu_item,
    say,
    wait_for,
    window,
)

SUBJECT = "Seed order for the March planting"
TAB = 0xFF09
DOWN = 0xFF54
RIGHT = 0xFF53
RETURN = 0xFF0D


def setup():
    showcase.setup_demo()


def open_composer():
    menu_item("File/New/Mail Message")
    return wait_for(lambda: window("Compose Message"), "the composer window")


def run():
    showcase.open_inbox(vertical=True)
    composer = open_composer()
    to_field = wait_for(lambda: find(composer, "text", "To:"), "the To field")
    subject_field = wait_for(lambda: labelled_field(composer, "Subject:"), "the Subject field")
    showcase.pause(1.5)

    with showcase.Recorder("send-later") as recording:
        to_field.queryComponent().grabFocus()
        showcase.type_slowly("juniper@example.org", delay=0.05)
        subject_field.queryComponent().grabFocus()
        showcase.type_slowly(SUBJECT, delay=0.05)
        showcase.press(TAB)
        showcase.pause(0.5)
        showcase.type_slowly(
            "Hi Juniper,\n\nwe would like to order 200 tomato seedlings and 80 basil plants.\n"
            "Please deliver them in the first week of March.\n\nAlice",
            delay=0.03,
        )
        showcase.pause(0.8)
        title = wait_for(lambda: window(SUBJECT), "the composer titled with the subject")
        # The header bar menu: File, Send Later. The keys walk the submenus.
        button = max(
            (
                node
                for node in descendants(title, "button")
                if node.name == "" and is_showing(node)
            ),
            key=lambda node: node.queryComponent().getExtents(pyatspi.DESKTOP_COORDS).x,
        )
        showcase.point_and_click(button)
        showcase.pause(0.8)
        for key in (DOWN, RIGHT, DOWN, DOWN, RIGHT):
            showcase.press(key)
            showcase.pause(0.5)
        showcase.pause(1.2)
        showcase.shot("send-later-menu")
        showcase.press(RETURN)
        wait_for(lambda: window(SUBJECT) is None, "the composer closes")
        showcase.pause(2.5)
    say("send later done")


main(setup, run, mock_args=showcase.MOCK_ARGS)
