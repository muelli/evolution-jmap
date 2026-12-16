# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Showcase: the folder tree with shared folders, a message and new mail."""

import datetime

import pyatspi

import showcase
from scenario import (
    Jmap,
    do_action,
    folder_cell,
    main,
    select_folder,
    wait_for,
)

ACCOUNT = showcase.ACCOUNT
OWNER = "owner@example.test"


def setup():
    showcase.setup_demo()


def expand(folder):
    select_folder(ACCOUNT, folder)
    cell = wait_for(lambda: folder_cell(ACCOUNT, folder), f"folder {folder!r}")
    if not cell.getState().contains(pyatspi.STATE_EXPANDED):
        do_action(cell, "expand or contract")


def run():
    server = Jmap()
    showcase.open_inbox(vertical=True)
    showcase.pause(2)
    showcase.click_message(showcase.INBOX.index("Plan for the spring season"))
    showcase.pause(4)
    showcase.shot("mail-reading")

    expand("Shared")
    expand(OWNER)
    select_folder(ACCOUNT, "Greenhouse Rota")
    showcase.click_message(1)
    showcase.pause(3)
    showcase.shot("mail-shared-folders")

    select_folder(ACCOUNT, "Inbox")
    showcase.pause(2)
    before = showcase.unread_count()
    with showcase.Recorder("mail-push") as recording:
        showcase.pause(3)
        raw = showcase.build_message(
            showcase.sender("Carol"),
            [showcase.ME],
            "Price list for the spring catalogue",
            "Hi Alice,\n\nthe price list is ready. Please have a look.\n\nCarol\n",
        )
        showcase.import_messages(
            server, server.mailbox_id("inbox"), [(raw, showcase.now(), ())]
        )
        wait_for(lambda: showcase.unread_count() == before + 1, "the new unread message")
        showcase.pause(3)
        showcase.click_message(len(showcase.INBOX))
        showcase.pause(3)
    showcase.shot("mail-after-push")


main(setup, run, mock_args=showcase.MOCK_ARGS)
