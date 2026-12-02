# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: a first run with File > New > Mail Account, defaults accepted.

The profile is empty. The scenario does what docs/USER-GUIDE.md tells a
Stalwart user to do: start a new mail account, select the account type
`JMAP`, and enter the server. It changes only the values that the guide
names and accepts each other default. Then it checks the items of
ci/gui-scenario/FIRST-RUN.md that this path can check.

1. File > New > Mail Account. Type the address on the Identity page and
   keep "Look up mail server details" on.
2. On Receiving Email, select `JMAP`. The page fills the server and the
   user name from the address. Enter the server and the port of the test
   server and clear TLS (the test server is on the loopback address).
3. Click Next until the assistant closes.
4. Answer one password question, with "remember" on.
5. The collection has the backend `jmap`. The mail account and the
   transport have the backend `jmap` and the method of the collection.
   The address book and the calendar have the backend `jmap`.
6. The Inbox shows, and the first message opens.
7. The address book and the calendar connect.
8. After a restart, Evolution asks no question and the Inbox loads again.
9. No log has a refused sign-in, an error or a warning of evolution-jmap.

With run.sh --live, the same steps run against a real server. The address
and the password are GUI_SCENARIO_USER and GUI_SCENARIO_PASSWORD.
"""

import os
import re
import time

import pyatspi

from scenario import (
    LIVE_PASSWORD,
    LIVE_USER,
    MOCK_PORT,
    SOURCES,
    ScenarioFailure,
    click_button,
    descendants,
    do_action,
    evolution,
    evolution_log,
    expect_log,
    find,
    folder_cell,
    is_showing,
    main,
    menu_item,
    restart_evolution,
    say,
    screenshot,
    select_folder,
    set_text,
    text_of,
    wait_find,
    wait_for,
    window,
)

ADDRESS = LIVE_USER or "alice@example.com"
PASSWORD = LIVE_PASSWORD or "scenario-secret"
SUBJECT = "Welcome to jmap-mockd"
QUESTIONS = ("Authentication request", "Mail authentication request")
# A line that tells that a sign-in failed, in any log of the run.
REFUSED = re.compile(r"authentication failed|AUTHENTICATION_FAILED", re.IGNORECASE)
OWN_WARNING = re.compile(r"^.* (WARN|ERROR) jmap_.*$", re.MULTILINE)
# Evolution signs in a new collection two times after the first prompt, and
# EDS cancels the first sign-in (see FIRST-RUN.md). Accept only those lines.
CANCELLED = re.compile(r"operation cancelled|failure=Client\(Cancelled\)")


def setup():
    say(f"setup: empty profile; the assistant makes an account for {ADDRESS}")


def _read_sources(directory):
    """Return {uid: text} of each source file in `directory`."""
    result = {}
    if os.path.isdir(directory):
        for entry in os.listdir(directory):
            if entry.endswith(".source"):
                with open(os.path.join(directory, entry), encoding="utf-8") as source:
                    result[entry[: -len(".source")]] = source.read()
    return result


def _value(text, group, key):
    """Return the value of `key` in `group` of a source, or None."""
    body = re.search(rf"^{re.escape(group)}$(.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL)
    if not body:
        return None
    found = re.search(rf"^{re.escape(key)}=(.*)$", body.group(1), re.MULTILINE)
    return found.group(1) if found else None


def _collection():
    """Return (uid, text) of the JMAP collection source, or None."""
    for uid, text in _read_sources(SOURCES).items():
        if "[Collection]" in text and _value(text, "[Collection]", "BackendName") == "jmap":
            return uid, text
    return None


def _children(uid):
    """Return {uid: text} of each child source of the collection `uid`.

    The registry keeps the children that the collection backend makes in its
    cache, and the mail sources of the assistant in SOURCES.
    """
    cache = os.path.join(os.environ.get("XDG_CACHE_HOME", ""), "evolution", "sources", uid)
    found = {**_read_sources(SOURCES), **_read_sources(cache)}
    return {
        child: text
        for child, text in found.items()
        if re.search(rf"^Parent={re.escape(uid)}$", text, re.MULTILINE)
    }


def _of_group(children, group):
    return [(child, text) for child, text in sorted(children.items()) if group in text]


def _question():
    """Return the showing password question of Evolution, or None."""
    app = evolution()
    if app is None:
        return None
    for i in range(app.childCount):
        candidate = app.getChildAtIndex(i)
        if is_showing(candidate) and any(
            find(candidate, "label", prefix=title) for title in QUESTIONS
        ):
            return candidate
    return None


def _answer(dialog):
    """Type the password into the question `dialog`, keep "remember" on, and click OK."""
    field = find(dialog, "password text")
    if field is None:
        raise ScenarioFailure("the password question has no password field")
    field.queryComponent().grabFocus()
    wait_for(lambda: field.getState().contains(pyatspi.STATE_FOCUSED), "the password field focused")
    # Small chunks: GTK loses a key of a long burst (see scenario.authenticate).
    for start in range(0, len(PASSWORD), 4):
        pyatspi.Registry.generateKeyboardEvent(0, PASSWORD[start : start + 4], pyatspi.KEY_STRING)
        time.sleep(0.05)
    remember = find(dialog, "check box")
    if remember is not None and not remember.getState().contains(pyatspi.STATE_CHECKED):
        do_action(remember)
    click_button(dialog, "OK")
    wait_for(lambda: _question() is None, "the password question to close")


def _page(assistant, title):
    """Wait for the showing page `title` of the assistant and return it."""

    def showing_page():
        for page in descendants(assistant, "scroll pane", max_depth=1):
            if page.name == title and is_showing(page):
                return page
        return None

    return wait_for(showing_page, f"the assistant page {title!r}")


def _next(assistant):
    button = wait_find("button", "Next", root=assistant, showing=True)
    wait_for(lambda: button.getState().contains(pyatspi.STATE_SENSITIVE), "Next sensitive")
    do_action(button)


def _field(page, label):
    """Return the text field just after the label `label` on `page`."""
    for node in descendants(page, "label"):
        if node.name == label and is_showing(node):
            relations = node.getRelationSet()
            for relation in relations:
                if relation.getRelationType() == pyatspi.RELATION_LABEL_FOR:
                    return relation.getTarget(0)
    raise ScenarioFailure(f"no field labelled {label!r}")


def _assistant_steps():
    menu_item("File/New/Mail Account")
    assistant = wait_for(lambda: window("Welcome"), "the mail assistant")
    _next(assistant)

    identity = _page(assistant, "Identity")
    lookup = wait_find("check box", prefix="Look up mail server details", root=identity)
    if not lookup.getState().contains(pyatspi.STATE_CHECKED):
        raise ScenarioFailure("the lookup of the mail server is off by default")
    address = [field for field in descendants(identity, "text") if is_showing(field)][0]
    set_text(address, ADDRESS)
    screenshot("identity")
    _next(assistant)

    receiving = _page(assistant, "Receiving Email")
    combo = [box for box in descendants(receiving, "combo box") if is_showing(box)][0]
    say(f"the lookup offers the server type {combo.name!r}")
    types = [item.name for item in descendants(combo, "menu item")]
    combo.querySelection().selectChild(types.index("JMAP"))
    server = _field(receiving, "Server:")
    wait_for(lambda: is_showing(server), "the JMAP server fields")
    user = _field(receiving, "Username:")
    if text_of(user) != ADDRESS:
        raise ScenarioFailure(f"the user name default is {text_of(user)!r}, not {ADDRESS!r}")
    # The mock, or the relay of run.sh --live, listens on the loopback address.
    set_text(server, "127.0.0.1")
    set_text(_field(receiving, "Port:"), MOCK_PORT)
    secure = wait_find("check box", "Use a secure connection (TLS)", root=receiving, showing=True)
    if secure.getState().contains(pyatspi.STATE_CHECKED):
        do_action(secure)
    screenshot("receiving-jmap")

    # Accept each later page as it is, as a user who clicks Next does.
    pages = []
    while True:
        button = wait_find("button", "Next", root=assistant)
        apply = find(assistant, "button", "Apply")
        current = [p.name for p in descendants(assistant, "scroll pane", max_depth=1) if is_showing(p)]
        pages.extend(name for name in current if name not in pages)
        if apply is not None and is_showing(apply):
            screenshot("done")
            do_action(apply)
            break
        if len(pages) > 12:
            raise ScenarioFailure(f"the assistant does not end; pages {pages}")
        _next(assistant)
        time.sleep(0.5)
    say(f"the assistant showed the pages {pages}")
    wait_for(lambda: window("Done") is None and window("Account Summary") is None, "the assistant to close")


def _expect_sources():
    uid, collection = wait_for(_collection, "the JMAP collection source")
    method = _value(collection, "[Authentication]", "Method")
    say(f"collection {uid}: method {method!r}")

    def mail_sources():
        children = _children(uid)
        found = {g: _of_group(children, g) for g in ("[Mail Account]", "[Mail Transport]")}
        return found if all(found.values()) else None

    mail = wait_for(mail_sources, "the mail account and transport of the collection")
    for group, sources in mail.items():
        if len(sources) != 1:
            raise ScenarioFailure(f"{len(sources)} {group} sources, not 1")
        child, text = sources[0]
        backend = _value(text, group, "BackendName")
        child_method = _value(text, "[Authentication]", "Method")
        if backend != "jmap" or child_method != method:
            raise ScenarioFailure(
                f"the {group} source {child} has backend {backend!r} and method "
                f"{child_method!r}, not 'jmap' and {method!r}"
            )
    say("the mail account and transport have the backend 'jmap' and the collection's method")

    def book_and_calendar():
        children = _children(uid)
        found = {g: _of_group(children, g) for g in ("[Address Book]", "[Calendar]")}
        return found if all(found.values()) else None

    for group, sources in wait_for(book_and_calendar, "the address book and the calendar").items():
        for child, text in sources:
            backend = _value(text, group, "BackendName")
            if backend != "jmap":
                raise ScenarioFailure(f"the {group} source {child} has backend {backend!r}")
    say("the address book and the calendar have the backend 'jmap'")
    return uid


def _account_name(uid):
    text = _of_group(_children(uid), "[Mail Account]")[0][1]
    return re.search(r"^DisplayName=(.*)$", text, re.MULTILINE).group(1)


def _open_first_message():
    table = wait_find("tree table", "Messages", showing=True)
    cell = wait_for(
        lambda: next(iter(descendants(table, "table cell")), None), "a message in the Inbox"
    )
    cell.queryComponent().grabFocus()
    do_action(cell)
    say("selected the first message of the Inbox")
    if not LIVE_USER:
        wait_find("table cell", SUBJECT, root=table)
    # The preview shows the body; an error shows an "Unable to retrieve message" bar.
    time.sleep(2)
    if find(evolution(), None, prefix="Unable to retrieve message"):
        raise ScenarioFailure("the message does not open: Unable to retrieve message")


def _select_first_book(account):
    """Select the first address book below the group of `account` in the source selector."""

    def first_book():
        # Each row also has cells with no name, for the icons.
        frame = window("Contacts")
        if frame is None:
            return None
        cells = [c for c in descendants(frame, "table cell") if is_showing(c) and c.name]
        names = [c.name for c in cells]
        if account in names and names.index(account) + 1 < len(cells):
            return cells[names.index(account) + 1]
        return None

    cell = wait_for(first_book, f"an address book of {account!r} in the source selector")
    cell.queryComponent().grabFocus()
    say(f"selected the address book {cell.name!r} of {account!r}")


def _expect_clean_logs():
    for log in ("evolution.log", "dbus.log"):
        lines = [line for line in evolution_log(log).splitlines() if not CANCELLED.search(line)]
        refused = [line for line in lines if REFUSED.search(line)]
        if refused:
            raise ScenarioFailure(f"{log} shows a refused sign-in:\n" + "\n".join(refused[:5]))
        own = [line for line in lines if OWN_WARNING.match(line)]
        if own:
            raise ScenarioFailure(f"{log} has warnings of evolution-jmap:\n" + "\n".join(own[:5]))
        say(f"log: no refused sign-in and no warning of evolution-jmap in {log}")


def run():
    _assistant_steps()

    dialog = wait_for(_question, "the password question of the new account")
    screenshot("password-question")
    say(f"question: {dialog.name!r}")
    _answer(dialog)
    uid = _expect_sources()

    account = _account_name(uid)
    select_folder(account, "Inbox")
    screenshot("inbox")
    _open_first_message()
    screenshot("message")

    expect_log(r"backend connected collection=calendar", "the calendar connected", log="dbus.log")
    menu_item("View/Window/Contacts")
    _select_first_book(account)
    screenshot("contacts")
    expect_log(
        r"backend connected collection=address book", "the address book connected", log="dbus.log"
    )
    menu_item("View/Window/Mail")
    time.sleep(3)
    if _question() is not None:
        screenshot("second-question")
        raise ScenarioFailure("a second password question shows after the first answer")

    restart_evolution()
    wait_for(lambda: folder_cell(account, "Inbox"), f"the Inbox of {account!r} after a restart")
    time.sleep(3)
    if _question() is not None:
        screenshot("question-after-restart")
        raise ScenarioFailure("Evolution asks for the password again after a restart")
    select_folder(account, "Inbox")
    screenshot("after-restart")
    say("the restart needs no new sign-in")
    _expect_clean_logs()


main(setup, run, mock_args=("--basic", f"{ADDRESS}:{PASSWORD}"))
