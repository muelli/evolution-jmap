# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: "Load image" for a contact photo that cannot load.

1. Under "Work Offline", a click makes no request. The preview tells the user
   to reconnect.
2. Online again, the photo server answers 404. The preview tells that the
   image did not load.
3. The photo server has the photo. The next click shows it, and the
   placeholder goes.
"""

import time

import contact_photo as cp
from scenario import (
    Jmap,
    ScenarioFailure,
    do_action,
    expect_no_errors,
    main,
    menu_item,
    say,
    screenshot,
    wait_find,
    wait_for,
)

NAME = "Olga Offlinephoto"
PLACEHOLDER = "Externally hosted image"
LOAD_BUTTON = "Load image"
OFFLINE = "You are offline. The image cannot be loaded until you reconnect."
NOT_LOADED = "The image could not be loaded."
SETTLE_SECONDS = 5


def load():
    """Click the button of the placeholder."""
    do_action(wait_find(None, LOAD_BUTTON, showing=True))
    say(f"clicked {LOAD_BUTTON!r}")


def run():
    Jmap()
    photos = cp.PhotoServer()
    cp.show_account_book()

    menu_item("File/Work Offline")
    cp.preview(NAME, "preview-offline")
    load()
    cp.wait_for_text(OFFLINE, "the offline message")
    screenshot("click-offline")
    if photos.requests:
        raise ScenarioFailure(f"the click offline made a request: {photos.requests}")
    say("preview: the click offline gives a message and makes no request")

    menu_item("File/Work Online")
    # The address book opens again, and can render the preview again.
    time.sleep(SETTLE_SECONDS)
    photos.missing.add("/photo.png")
    load()
    cp.wait_for_text(NOT_LOADED, "the message of the failed load")
    screenshot("click-missing")
    if photos.requests != ["/photo.png"]:
        raise ScenarioFailure(f"unexpected requests: {photos.requests}")
    say("preview: a photo that is not there gives a message")

    photos.missing.clear()
    load()
    wait_for(
        lambda: not any(PLACEHOLDER in text for text in cp.preview_texts()),
        "the placeholder gone",
    )
    screenshot("click-loaded")
    if photos.requests != ["/photo.png"] * 2:
        raise ScenarioFailure(f"unexpected requests: {photos.requests}")
    say("preview: the next click shows the photo")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(lambda: cp.setup([cp.card("photo-offline", NAME, cp.PHOTO_URL)]), run, component="addressbook")
