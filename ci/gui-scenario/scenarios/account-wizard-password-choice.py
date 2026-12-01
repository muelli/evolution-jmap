# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: pick a password account in the wizard of a server with OAuth 2.0.

When a server publishes OAuth 2.0 metadata, the JMAP lookup worker adds two
results: OAuth 2.0 first, and a password account after it. Each other
scenario writes its account files directly, so the wizard and the lookup
had no GUI coverage.

The scenario starts the mock with `--oauth2` and `--basic`. It does these
steps in File > New > Collection Account:

1. Enter the address and the server, and look up only JMAP.
2. The results list shows both JMAP results, and OAuth 2.0 is on.
3. Clear OAuth 2.0, set the password result, and finish.
4. The collection gets security method `none` and no `[JMAP OAuth2]`
   group. Answer the password question of the account.
5. The address book and the calendar of the collection also have method
   `none`, connect with that password, and ask no second question.

6. The wizard also makes a JMAP mail account and transport, and an
   identity with the address. The Inbox of the account shows in the
   folder tree.

With run.sh --live, the same steps run against a real server. The address
and the password are GUI_SCENARIO_USER and GUI_SCENARIO_PASSWORD.
"""

import os
import re
import time

import pyatspi

from scenario import (
    JMAP_URL,
    LIVE_PASSWORD,
    LIVE_USER,
    SOURCES,
    ScenarioFailure,
    click_button,
    descendants,
    do_action,
    evolution,
    expect_log,
    expect_no_errors,
    find,
    folder_cell,
    is_showing,
    main,
    menu_item,
    say,
    screenshot,
    set_text,
    wait_find,
    wait_for,
    window,
)

WIZARD = "New Collection Account"
OAUTH2 = "JMAP account (OAuth 2.0)"
PASSWORD_RESULT = "JMAP account (password)"
ADDRESS = LIVE_USER or "alice@example.com"
PASSWORD = LIVE_PASSWORD or "scenario-secret"
OTHER_LOOKUPS = (
    "Look up for a CalDAV/CardDAV server",
    "Look up in SRV records",
    "Look up configuration with e-mail domain",
)


def setup():
    say(f"setup: no account; the wizard makes one for {ADDRESS}")


def _read_sources(directory):
    """Return {uid: text} of each source file in `directory`."""
    result = {}
    if os.path.isdir(directory):
        for entry in os.listdir(directory):
            if entry.endswith(".source"):
                with open(os.path.join(directory, entry), encoding="utf-8") as source:
                    result[entry[: -len(".source")]] = source.read()
    return result


def _jmap_collection():
    """Return (uid, text) of the JMAP collection source, or None."""
    for uid, text in _read_sources(SOURCES).items():
        if "[Collection]" in text and re.search(r"^BackendName=jmap$", text, re.MULTILINE):
            return uid, text
    return None


def _methods(text):
    """Return each `Method=` value of the `[Authentication]` group of a source."""
    group = re.search(r"^\[Authentication\]$(.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL)
    return re.findall(r"^Method=(.*)$", group.group(1), re.MULTILINE) if group else []


def _children(uid):
    """Return {uid: text} of each child source of the collection `uid`.

    A collection backend keeps its children in its own directory in the
    cache, not in SOURCES.
    """
    cache = os.path.join(os.environ.get("XDG_CACHE_HOME", ""), "evolution", "sources", uid)
    return _read_sources(cache)


def _mail_sources(uid):
    """Return {group: (source uid, text)} of the mail sources of collection `uid`.

    The group is "[Mail Account]", "[Mail Transport]" or "[Mail Identity]".
    """
    found = {}
    sources = {**_read_sources(SOURCES), **_children(uid)}
    for child, text in sources.items():
        if not re.search(rf"^Parent={re.escape(uid)}$", text, re.MULTILINE):
            continue
        for group in ("[Mail Account]", "[Mail Transport]", "[Mail Identity]"):
            if group in text:
                found[group] = (child, text)
    return found


def _group_value(text, group, key):
    """Return the value of `key` in `group` of a source, or None."""
    match = re.search(rf"^{re.escape(group)}$(.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL)
    if not match:
        return None
    value = re.search(rf"^{key}=(.*)$", match.group(1), re.MULTILINE)
    return value.group(1) if value else None


def _check_box(table, prefix):
    """Return the check box cell of the result row whose text starts with `prefix`."""
    text = wait_find("table cell", prefix=prefix, root=table)
    return text.parent.getChildAtIndex(0)


def _is_checked(table, prefix):
    return _check_box(table, prefix).getState().contains(pyatspi.STATE_CHECKED)


def _set_result(table, prefix, enabled):
    """Set the check box of a result row with real mouse clicks.

    The "toggle" action of the cell has no effect: the wizard takes the new
    value from the renderer, and the renderer still holds the last drawn
    row. The extents of the check box cell over AT-SPI ignore the indent of
    the row, so click from the left edge of the text towards the left until
    the state changes. A click that misses only selects the row.
    """
    if _is_checked(table, prefix) == enabled:
        return
    text = wait_find("table cell", prefix=prefix, root=table)
    extents = text.queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
    y = extents.y + extents.height // 2
    for offset in range(6, 60, 4):
        pyatspi.Registry.generateMouseEvent(extents.x - offset, y, "b1c")
        try:
            wait_for(lambda: _is_checked(table, prefix) == enabled, f"{prefix!r} set", timeout=1)
        except ScenarioFailure:
            continue
        say(f"result {prefix!r}: enabled={enabled}")
        return
    raise ScenarioFailure(f"no click sets the result {prefix!r} to {enabled}")


def _password_dialog():
    """Return the showing password question of the account, or None.

    The mail account or the collection can ask first. The two questions
    have different titles.
    """
    app = evolution()
    if app is None:
        return None
    for i in range(app.childCount):
        candidate = app.getChildAtIndex(i)
        if is_showing(candidate) and any(
            find(candidate, "label", prefix=title)
            for title in ("Authentication request", "Mail authentication request")
        ):
            return candidate
    return None


def run():
    menu_item("File/New/Collection Account")
    wizard = wait_for(lambda: window(WIZARD), "the collection account wizard")

    details = wait_find("panel", "User details", root=wizard)
    # The Server field is in the closed expander, and comes first in the tree.
    server, address = list(descendants(details, "text"))[:2]
    set_text(address, ADDRESS)
    do_action(wait_find("toggle button", "Advanced Options", root=wizard))
    wait_for(lambda: is_showing(server), "the Server field")
    set_text(server, JMAP_URL)
    for other in OTHER_LOOKUPS:
        box = wait_find("check box", other, root=wizard)
        if box.getState().contains(pyatspi.STATE_CHECKED):
            do_action(box)
    do_action(wait_find("button", "Look Up", root=wizard))
    wait_find("label", prefix="Found 2 candidates", root=wizard, showing=True)
    next_button = wait_find("button", "Next", root=wizard)
    wait_for(lambda: next_button.getState().contains(pyatspi.STATE_SENSITIVE), "Next sensitive")
    do_action(next_button)

    table = wait_find("tree table", root=wizard, showing=True)
    screenshot("both-results")
    if not _is_checked(table, OAUTH2):
        raise ScenarioFailure("the OAuth 2.0 result is not the default")
    if _is_checked(table, PASSWORD_RESULT):
        raise ScenarioFailure("the password result is on by default, next to OAuth 2.0")
    say("the wizard lists both results, with OAuth 2.0 on")

    _set_result(table, OAUTH2, False)
    _set_result(table, PASSWORD_RESULT, True)
    screenshot("password-picked")
    do_action(next_button)
    do_action(wait_find("button", "Finish", root=wizard, showing=True))
    wait_for(lambda: window(WIZARD) is None, "the wizard to close")

    uid, collection = wait_for(_jmap_collection, "the JMAP collection source")
    if _methods(collection) != ["none"]:
        raise ScenarioFailure(f"the collection has methods {_methods(collection)}, not ['none']")
    if "[JMAP OAuth2]" in collection:
        raise ScenarioFailure("the password collection has a [JMAP OAuth2] group")
    say("the collection has method 'none' and no OAuth 2.0 values")

    dialog = wait_for(_password_dialog, "the password question of the account")
    screenshot("password-question")
    field = find(dialog, "password text")
    field.queryComponent().grabFocus()
    wait_for(lambda: field.getState().contains(pyatspi.STATE_FOCUSED), "the password field focused")
    # Small chunks: GTK loses a key of a long burst (see `authenticate`).
    for start in range(0, len(PASSWORD), 4):
        pyatspi.Registry.generateKeyboardEvent(0, PASSWORD[start : start + 4], pyatspi.KEY_STRING)
        time.sleep(0.05)
    click_button(dialog, "OK")
    wait_for(lambda: _password_dialog() is None, "the password question to close")

    def address_book_and_calendar():
        texts = _children(uid).values()
        return any("[Address Book]" in text for text in texts) and any(
            "[Calendar]" in text for text in texts
        )

    wait_for(address_book_and_calendar, "the address book and the calendar of the collection")
    children = _children(uid)
    for child, text in sorted(children.items()):
        methods = _methods(text)
        if methods != ["none"]:
            raise ScenarioFailure(f"child {child} has methods {methods}, not ['none']")
    say(f"each of the {len(children)} children has method 'none'")

    mail = wait_for(
        lambda: (lambda found: found if len(found) == 3 else None)(_mail_sources(uid)),
        "the mail account, transport and identity of the collection",
    )
    for group in ("[Mail Account]", "[Mail Transport]"):
        child, text = mail[group]
        backend = _group_value(text, group, "BackendName")
        if backend != "jmap":
            raise ScenarioFailure(f"the {group} source {child} has backend {backend!r}, not 'jmap'")
        if _methods(text) != ["none"]:
            raise ScenarioFailure(f"the {group} source {child} has methods {_methods(text)}")
    address = _group_value(mail["[Mail Identity]"][1], "[Mail Identity]", "Address")
    if address != ADDRESS:
        raise ScenarioFailure(f"the identity has the address {address!r}, not {ADDRESS!r}")
    say("the wizard made a JMAP mail account and transport, and the identity")

    account = re.search(r"^DisplayName=(.*)$", mail["[Mail Account]"][1], re.MULTILINE).group(1)
    wait_for(lambda: folder_cell(account, "Inbox"), f"the Inbox of {account!r} in the folder tree")
    screenshot("mail-folders")
    say(f"the folder tree shows the Inbox of {account!r}")

    expect_log(
        r"backend connected collection=calendar .*uses_oauth2=false",
        "the calendar connected with the password",
        log="dbus.log",
    )
    # A second question would show within the same connect as the calendar.
    time.sleep(3)
    screenshot("connected-with-a-password")
    if _password_dialog() is not None:
        raise ScenarioFailure("a second password question shows after the first answer")
    expect_no_errors()
    expect_no_errors(log="dbus.log")


main(setup, run, mock_args=("--oauth2", "--basic", f"{ADDRESS}:{PASSWORD}"))
