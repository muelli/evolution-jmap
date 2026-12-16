# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: what the preview does with an http(s) contact photo.

A contact has a photo at an http URL. The scenario selects the contact in
the preview and waits, then checks three things.

First, whether the local http photo server saw a request. Do not trust a
"no request" result unless this scenario sees the photo server up and
reachable first (checked with a direct fetch before the Evolution part of
the scenario runs), since a routing problem would also show as "no
request" for the wrong reason. If a request does happen, that is a privacy
leak: a server that controls the photo URL can use it to detect when, and
how often, a person views a contact.

Second, whether the preview says so. Stock Evolution shows a broken image
icon and never names the URL. The placeholder of jmap-ui replaces it with
a label and the URL in full, so the user can read where the image claims
to be.

Third, that clicking the "Load image" button is the one thing that makes a
request happen, and that it makes exactly one, not zero and not a retry
storm.

Fourth, item 178's own check: Evolution's contact formatter pastes a vCard's
PHOTO URI into the page without escaping it, so a crafted URI can break out
of the `src="..."` attribute and inject arbitrary markup, including a forged
button of the placeholder's own class and an attacker-chosen value. Before
the fix, that forged button reached the same native click handler as the
real one, because the class was a fixed string. This asserts a click on
such a forged button makes no request.
"""

import time
import urllib.request

import contact_photo as cp
from scenario import (
    Jmap,
    ScenarioFailure,
    do_action,
    expect_no_errors,
    main,
    say,
    screenshot,
    wait_find,
    wait_for,
)

NAME = "Helen Httpphoto"
WAIT_SECONDS = 10
# The label of the placeholder, as jmap-ui writes it in English.
PLACEHOLDER = "Externally hosted image"
# The text of the button that fetches the photo, as jmap-ui writes it.
LOAD_BUTTON = "Load image"

# Item 178: a contact whose PHOTO URI breaks out of the formatter's
# unescaped `src="..."` attribute and injects a forged button of the
# placeholder's own class, pointing at a different, "evil" URL.
FORGED_NAME = "Forged Load Button Test"
FORGED_LOAD_TEXT = "Forged Load image"
EVIL_PATH = "/forged-ab.png"
EVIL_URL = f"http://127.0.0.1:{cp.PHOTO_PORT}{EVIL_PATH}"
FORGED_PHOTO_URI = (
    f'{cp.PHOTO_URL}">'
    f'<button type="button" class="__jmap-external-photo-load" '
    f'value="{EVIL_URL}">{FORGED_LOAD_TEXT}</button>'
    '<img src="'
)

CARDS = [
    cp.card("photo-fetch", NAME, cp.PHOTO_URL),
    cp.card("forged-load-button", FORGED_NAME, FORGED_PHOTO_URI),
]


def run():
    server = Jmap()
    photos = cp.PhotoServer()

    with urllib.request.urlopen(cp.PHOTO_URL, timeout=5) as response:
        if response.status != 200:
            raise ScenarioFailure(f"the photo server answered {response.status}")
    if photos.requests != ["/photo.png"]:
        raise ScenarioFailure(f"the photo server is not reachable: {photos.requests}")
    photos.requests.clear()
    say("photo server: reachable directly, request log cleared")

    cp.show_account_book()
    cp.preview(NAME, "preview")
    time.sleep(WAIT_SECONDS)
    screenshot("after-wait")

    if photos.requests:
        raise ScenarioFailure(f"the preview fetched the http photo: {photos.requests}")
    say(f"photo server: no request for the http photo after {WAIT_SECONDS}s")

    texts = cp.wait_for_text(PLACEHOLDER, "the placeholder of the external photo")
    if not any(cp.PHOTO_URL in text for text in texts):
        raise ScenarioFailure(f"the placeholder does not name the URL: {texts}")
    say(f"preview: the placeholder names {cp.PHOTO_URL}")
    if photos.requests:
        raise ScenarioFailure(f"the placeholder fetched the http photo: {photos.requests}")

    server_id = cp.card_ids(server)[NAME]
    if server.get("ContactCard", server_id)["media"]["p1"]["uri"] != cp.PHOTO_URL:
        raise ScenarioFailure("the server lost the photo URL")

    button = wait_find(None, LOAD_BUTTON, showing=True)
    do_action(button)
    say(f"clicked {LOAD_BUTTON!r}")

    wait_for(lambda: photos.requests or None, "the photo server to see the click's request")
    time.sleep(2)
    screenshot("after-click")
    if photos.requests != ["/photo.png"]:
        raise ScenarioFailure(f"the click made an unexpected request shape: {photos.requests}")
    say(f"photo server: exactly one request after the click: {photos.requests}")

    cp.preview(FORGED_NAME, "forged-preview")
    time.sleep(WAIT_SECONDS)
    screenshot("forged-after-wait")
    forged_button = wait_find(None, FORGED_LOAD_TEXT, showing=True)
    do_action(forged_button)
    time.sleep(2)
    screenshot("forged-after-click")
    if EVIL_PATH in photos.requests:
        raise ScenarioFailure(
            f"a forged load button injected through a vCard field fetched "
            f"its URL: {photos.requests}"
        )
    say("address book preview: a forged load button made no request")

    expect_no_errors()
    expect_no_errors("dbus.log")


main(lambda: cp.setup(CARDS), run, component="addressbook")
