# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The checks of ci/gui-scenario/FIRST-RUN.md, for each first-run scenario.

A first-run scenario adds the account through one path of the GUI. Then it
calls answer_question() and check_account(). Each path must give the same
result, so the checks are in this module.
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
    Jmap,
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
    labelled_by_name,
    menu_item,
    restart_evolution,
    say,
    screenshot,
    select_folder,
    set_text,
    type_password,
    wait_find,
    wait_for,
    window,
)

ADDRESS = LIVE_USER or "alice@example.com"
PASSWORD = LIVE_PASSWORD or "scenario-secret"
SUBJECT = "Welcome to jmap-mockd"
QUESTIONS = ("Authentication request", "Mail authentication request")
# A line that tells that a sign-in failed, in any log of the run.
COLLECTION_WIZARD = "New Collection Account"
# The lookups of the collection wizard. Each one is on by default.
LOOKUPS = (
    "Look up for a CalDAV/CardDAV server",
    "Look up in SRV records",
    "Look up configuration with e-mail domain",
)
REFUSED = re.compile(r"authentication failed|AUTHENTICATION_FAILED", re.IGNORECASE)
OWN_WARNING = re.compile(r"^.* (WARN|ERROR) jmap_.*$", re.MULTILINE)
# Evolution signs in a new collection two times after the first prompt, and
# EDS cancels the first sign-in (see FIRST-RUN.md). Accept only those lines.
CANCELLED = re.compile(r"operation cancelled|failure=Client\(Cancelled\)")
# The mock serves a password account for ADDRESS only.
MOCK_ARGS = ("--basic", f"{ADDRESS}:{PASSWORD}")
# A live server keeps the objects of earlier runs, so each run uses new names.
RUN_TAG = time.strftime("%Y%m%d%H%M%S")
CONTACT_NAME = f"First Run Contact {RUN_TAG}"
EVENT_TITLE = f"First Run Event {RUN_TAG}"


def read_sources(directory):
    """Return {uid: text} of each source file in `directory`."""
    result = {}
    if os.path.isdir(directory):
        for entry in os.listdir(directory):
            if entry.endswith(".source"):
                with open(os.path.join(directory, entry), encoding="utf-8") as source:
                    result[entry[: -len(".source")]] = source.read()
    return result


def value(text, group, key):
    """Return the value of `key` in `group` of a source, or None."""
    body = re.search(rf"^{re.escape(group)}$(.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL)
    if not body:
        return None
    found = re.search(rf"^{re.escape(key)}=(.*)$", body.group(1), re.MULTILINE)
    return found.group(1) if found else None


def collection():
    """Return (uid, text) of the JMAP collection source, or None."""
    for uid, text in read_sources(SOURCES).items():
        if "[Collection]" in text and value(text, "[Collection]", "BackendName") == "jmap":
            return uid, text
    return None


def children(uid):
    """Return {uid: text} of each child source of the collection `uid`.

    The registry keeps the children that the collection backend makes in its
    cache, and the mail sources of the assistant in SOURCES.
    """
    cache = os.path.join(os.environ.get("XDG_CACHE_HOME", ""), "evolution", "sources", uid)
    found = {**read_sources(SOURCES), **read_sources(cache)}
    return {
        child: text
        for child, text in found.items()
        if re.search(rf"^Parent={re.escape(uid)}$", text, re.MULTILINE)
    }


def of_group(sources, group):
    return [(child, text) for child, text in sorted(sources.items()) if group in text]


def question():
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


def answer_question():
    """Wait for the password question, type the password, keep "remember" on, and click OK."""
    dialog = wait_for(question, "the password question of the new account")
    screenshot("password-question")
    say(f"question: {dialog.name!r}")
    field = find(dialog, "password text")
    if field is None:
        raise ScenarioFailure("the password question has no password field")
    field.queryComponent().grabFocus()
    wait_for(lambda: field.getState().contains(pyatspi.STATE_FOCUSED), "the password field focused")
    type_password(field, PASSWORD)
    remember = find(dialog, "check box")
    if remember is not None and not remember.getState().contains(pyatspi.STATE_CHECKED):
        do_action(remember)
    click_button(dialog, "OK")
    wait_for(lambda: question() is None, "the password question to close")


def expect_sources():
    """Check item 2 of the checklist, and return the uid of the collection."""
    uid, text = wait_for(collection, "the JMAP collection source")
    method = value(text, "[Authentication]", "Method")
    say(f"collection {uid}: method {method!r}")

    def mail_sources():
        found = {g: of_group(children(uid), g) for g in ("[Mail Account]", "[Mail Transport]")}
        return found if all(found.values()) else None

    mail = wait_for(mail_sources, "the mail account and transport of the collection")
    for group, sources in mail.items():
        if len(sources) != 1:
            raise ScenarioFailure(f"{len(sources)} {group} sources, not 1")
        child, child_text = sources[0]
        backend = value(child_text, group, "BackendName")
        child_method = value(child_text, "[Authentication]", "Method")
        if backend != "jmap" or child_method != method:
            raise ScenarioFailure(
                f"the {group} source {child} has backend {backend!r} and method "
                f"{child_method!r}, not 'jmap' and {method!r}"
            )
    say("the mail account and transport have the backend 'jmap' and the collection's method")

    def book_and_calendar():
        found = {g: of_group(children(uid), g) for g in ("[Address Book]", "[Calendar]")}
        return found if all(found.values()) else None

    for group, sources in wait_for(book_and_calendar, "the address book and the calendar").items():
        for child, child_text in sources:
            backend = value(child_text, group, "BackendName")
            if backend != "jmap":
                raise ScenarioFailure(f"the {group} source {child} has backend {backend!r}")
    say("the address book and the calendar have the backend 'jmap'")
    return uid


def account_name(uid):
    text = of_group(children(uid), "[Mail Account]")[0][1]
    return re.search(r"^DisplayName=(.*)$", text, re.MULTILINE).group(1)


def open_first_message():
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


def _in_selected_page(node):
    """Return True if a "page tab" ancestor of `node` is selected.

    The window keeps a hidden notebook page for each other view, each with
    its own tree, for example an unshown "Mail Folder Tree". A hidden page's
    tree can still report `STATE_SHOWING`: Evolution's ETable and ETree
    accessible objects (the mail message list, and so on) do not clear it
    when their page stops being the active one. The page tab itself has no
    such bug, so its own selected state is the reliable check.
    """
    node = node.parent
    while node is not None:
        try:
            if node.getRoleName() == "page tab":
                return node.getState().contains(pyatspi.STATE_SELECTED)
        except Exception:  # noqa: BLE001
            return False
        node = node.parent
    return False


def _source_selector(view):
    """Return the source selector tree of `view`'s active page, or None.

    The source selector sits in the left pane, the content pane in the
    right. This function never reads the content pane. The content pane
    can hold an ETable, and a read of its cells can hit a stock Evolution
    crash while the server connection replaces a cell view
    (gal-a11y-e-cell-text.c, GNOME/evolution#3170).
    """
    frame = window(view)
    if frame is None:
        return None
    return next((tree for tree in descendants(frame, "tree table") if _in_selected_page(tree)), None)


def select_first_source(account, view, kind):
    """Select the first source below the group of `account` in the source selector of `view`."""

    last = {"saw": "no probe"}

    def first_source():
        tree = _source_selector(view)
        if tree is None:
            last["saw"] = f"no showing source selector of window {view!r}"
            return None
        # Each row also has cells with no name, for the icons.
        cells = [c for c in descendants(tree, "table cell") if is_showing(c) and c.name]
        names = [c.name for c in cells]
        last["saw"] = f"cells {names!r}"
        if account in names and names.index(account) + 1 < len(cells):
            return cells[names.index(account) + 1]
        return None

    cell = wait_for(
        first_source,
        f"{kind} of {account!r} in the source selector",
        seen=lambda: last["saw"],
    )
    cell.queryComponent().grabFocus()
    say(f"selected the {kind} {cell.name!r} of {account!r}")


def _checked(node):
    return node.getState().contains(pyatspi.STATE_CHECKED)


def _result_checked(table, prefix):
    """Return True if the check box of the result row that starts with `prefix` is on."""
    text = wait_find("table cell", prefix=prefix, root=table)
    return _checked(text.parent.getChildAtIndex(0))


def collection_wizard(result, off=()):
    """Add the account with File > New > Collection Account, and accept each default.

    The lookup must turn `result` on and each result in `off` off.
    """
    menu_item("File/New/Collection Account")
    wizard = wait_for(lambda: window(COLLECTION_WIZARD), "the collection account wizard")

    details = wait_find("panel", "User details", root=wizard)
    # The Server field is in the closed expander, and comes first in the tree.
    server_field, address = list(descendants(details, "text"))[:2]
    set_text(address, ADDRESS)
    do_action(wait_find("toggle button", "Advanced Options", root=wizard))
    wait_for(lambda: is_showing(server_field), "the Server field")
    set_text(server_field, JMAP_URL)
    for lookup in LOOKUPS:
        if not _checked(wait_find("check box", lookup, root=wizard)):
            raise ScenarioFailure(f"the lookup {lookup!r} is off by default")
    screenshot("details")
    do_action(wait_find("button", "Look Up", root=wizard))
    found = wait_find("label", prefix="Found ", root=wizard, showing=True, timeout=120)
    say(f"the lookup says {found.name!r}")
    next_button = wait_find("button", "Next", root=wizard)
    wait_for(lambda: next_button.getState().contains(pyatspi.STATE_SENSITIVE), "Next sensitive")
    do_action(next_button)

    table = wait_find("tree table", root=wizard, showing=True)
    cells = descendants(table, "table cell")
    names = sorted({cell.name.splitlines()[0] for cell in cells if cell.name})
    screenshot("results")
    say(f"the results table shows {names}")
    if not _result_checked(table, result):
        raise ScenarioFailure(f"the result {result!r} is not on by default")
    for other in off:
        if _result_checked(table, other):
            raise ScenarioFailure(f"the result {other!r} is on by default, next to {result!r}")

    do_action(next_button)
    do_action(wait_find("button", "Finish", root=wizard, showing=True))
    wait_for(lambda: window(COLLECTION_WIZARD) is None, "the wizard to close")


def server():
    """Return a JMAP client that signs in as the account of the scenario."""
    return Jmap(user=ADDRESS, password=PASSWORD, rebase=bool(LIVE_USER))


def editor_field(editor, labels):
    """Return the text field of `editor` that one of `labels` names, or the focused field."""
    fields = list(descendants(editor, "text"))
    for field in fields:
        if labelled_by_name(field) in labels:
            return field
    for field in fields:
        if field.getState().contains(pyatspi.STATE_FOCUSED):
            return field
    return None


def new_object(path, title, labels, content, what, save):
    """Open a new editor with the menu item `path`, type `content`, and click `save`."""
    menu_item(path)
    editor = wait_for(lambda: window(title), f"the editor {title!r}")
    field = wait_for(lambda: editor_field(editor, labels), f"the field {labels[0]!r} of {what}")
    set_text(field, content)
    screenshot(f"new-{what.replace(' ', '-')}")
    click_button(editor, save)
    wait_for(lambda: window(title) is None, f"the editor {title!r} to close")


def expect_on_server(type_name, matches, what):
    """Wait until the server has an object of `type_name` for which `matches` is true."""
    client = server()

    def found():
        objects = client.call(f"{type_name}/get", {"ids": None})["list"]
        return next((item for item in objects if matches(item)), None)

    item = wait_for(found, f"the server has {what}", timeout=30)
    say(f"server: {type_name} {item['id']} is {what}")


def expect_new_contact():
    """Check the contact half of item 5: a new contact saves and reaches the server."""
    new_object(
        "File/New/Contact",
        "Contact Editor",
        ("Full Name...", "Full Name…"),
        CONTACT_NAME,
        "the new contact",
        "Save",
    )
    expect_on_server(
        "ContactCard",
        lambda card: (card.get("name") or {}).get("full") == CONTACT_NAME,
        f"the contact {CONTACT_NAME!r}",
    )


def expect_new_event(account):
    """Check the event half of item 5: a new event saves and reaches the server."""
    menu_item("View/Window/Calendar")
    select_first_source(account, "Calendar", "calendar")
    screenshot("calendar")
    new_object(
        "File/New/Appointment",
        "Appointment",
        ("Summary:",),
        EVENT_TITLE,
        "the new event",
        "Save and Close",
    )
    expect_on_server(
        "CalendarEvent",
        lambda event: event.get("title") == EVENT_TITLE,
        f"the event {EVENT_TITLE!r}",
    )


def expect_clean_logs():
    for log in ("evolution.log", "dbus.log"):
        lines = [line for line in evolution_log(log).splitlines() if not CANCELLED.search(line)]
        refused = [line for line in lines if REFUSED.search(line)]
        if refused:
            raise ScenarioFailure(f"{log} shows a refused sign-in:\n" + "\n".join(refused[:5]))
        own = [line for line in lines if OWN_WARNING.match(line)]
        if own:
            raise ScenarioFailure(f"{log} has warnings of evolution-jmap:\n" + "\n".join(own[:5]))
        say(f"log: no refused sign-in and no warning of evolution-jmap in {log}")


def check_account():
    """Check items 2 to 7 of the checklist after the password answer."""
    uid = expect_sources()

    account = account_name(uid)
    select_folder(account, "Inbox")
    screenshot("inbox")
    open_first_message()
    screenshot("message")

    expect_log(r"backend connected collection=calendar", "the calendar connected", log="dbus.log")
    menu_item("View/Window/Contacts")
    select_first_source(account, "Contacts", "address book")
    screenshot("contacts")
    expect_log(
        r"backend connected collection=address book", "the address book connected", log="dbus.log"
    )
    expect_new_contact()
    expect_new_event(account)
    menu_item("View/Window/Mail")
    time.sleep(3)
    if question() is not None:
        screenshot("second-question")
        raise ScenarioFailure("a second password question shows after the first answer")

    restart_evolution()
    wait_for(lambda: folder_cell(account, "Inbox"), f"the Inbox of {account!r} after a restart")
    time.sleep(3)
    if question() is not None:
        screenshot("question-after-restart")
        raise ScenarioFailure("Evolution asks for the password again after a restart")
    select_folder(account, "Inbox")
    screenshot("after-restart")
    say("the restart needs no new sign-in")
    expect_clean_logs()
