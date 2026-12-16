# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: an upgrade and a downgrade keep the password of an account.

Users install a new version over a profile that an older version made. An
account with a password must connect with the stored password after the
upgrade and after a downgrade, with no password question. The scenario
upgrade-downgrade uses an account with no password, so it does not check
this.

The mock runs with `--basic`. The collection account has a user name and
mail, contacts and calendars. The scenario does these steps:

1. Old version. Install the released package. Answer the "Mail
   authentication request" dialog with the password and "remember". Show a
   message, a contact and an event.
2. New version. Install the components of this build.
3. Old version again. Install the released package.

Before each start, the server gets a new message, a new contact and a new
event. Each of them shows only when its process sends the stored password,
because the mock refuses a request without it. In steps 2 and 3, a password
question fails the scenario.
"""

import os
import socket
import time

from scenario import (
    MOCK_PORT,
    SOURCES,
    Jmap,
    ScenarioFailure,
    authenticate,
    descendants,
    evolution,
    folder_cell,
    main,
    pyatspi,
    say,
    screenshot,
    select_folder,
    select_message,
    wait_for,
    write_collection_mail_account,
)
from upgrade import (
    HUNG_QUITS,
    PHASE,
    install_new,
    install_old,
    log_mark,
    our_warnings,
    quit_all,
    shows_text,
    start,
)

ACCOUNT = "JMAP scenario mail"
USER = "alice"
PASSWORD = "upgrade-secret"
# The mock already has a book "Personal". A second one with that name has no fixed row order.
BOOK = "Upgrade"


def server():
    return Jmap(user=USER, password=PASSWORD)


def _mock_reachable():
    try:
        with socket.create_connection(("127.0.0.1", int(MOCK_PORT)), timeout=1):
            return True
    except OSError:
        return False


def password_question():
    """Return a showing password dialog of Evolution, or None."""
    app = evolution()
    if app is None:
        return None
    for dialog in descendants(app, "dialog"):
        if "authentication request" in (dialog.name or "").lower():
            return dialog
    return None


def add_on_server(phase):
    """Add a message, a contact and an event that no cache has yet."""
    jmap = server()
    tag = phase.title().replace(" ", "")
    jmap.call(
        "Email/set",
        {
            "create": {
                "e": {
                    "mailboxIds": {jmap.mailbox_id("inbox"): True},
                    "from": [{"name": "Bob", "email": "bob@example.com"}],
                    "to": [{"name": "Alice", "email": "alice@example.com"}],
                    "subject": f"Mail for {phase}",
                    "receivedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                    "keywords": {},
                    "bodyValues": {"b": {"value": f"The body for {phase}."}},
                    "textBody": [{"partId": "b", "type": "text/plain"}],
                }
            }
        },
    )
    books = {name: book_id for book_id, name in jmap.names("AddressBook").items()}
    calendars = {name: calendar_id for calendar_id, name in jmap.names("Calendar").items()}
    jmap.create(
        "ContactCard",
        {
            "@type": "Card",
            "version": "1.0",
            "uid": f"contact-{tag}",
            "addressBookIds": {books[BOOK]: True},
            "name": {"full": f"Contact {tag}"},
        },
    )
    hour = {"old": 9, "new": 13, "old again": 16}[phase]
    jmap.create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": f"event-{tag}",
            "calendarIds": {calendars["Personal"]: True},
            "title": f"Event {tag}",
            "start": time.strftime(f"%Y-%m-%dT{hour:02}:00:00", time.gmtime()),
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
        },
    )
    say(f"server: a new message, contact and event for {phase!r}")
    return tag


def wait_or_asked(found, what):
    """Wait for `found` to return a value; fail on a password question."""

    def check():
        if password_question() is not None:
            return "asked"
        return found()

    if wait_for(check, what, timeout=90) == "asked":
        screenshot(f"{PHASE[0].replace(' ', '-')}-password-question")
        raise ScenarioFailure(f"{PHASE[0]}: Evolution asks for the password while {what}")


def show_mail(phase):
    # select_folder dismisses a password question, so look for one first.
    wait_or_asked(lambda: folder_cell(ACCOUNT, "Inbox"), "waiting for the folders of the account")
    select_folder(ACCOUNT, "Inbox")
    subject = f"Mail for {phase}"
    wait_or_asked(lambda: shows_text(subject), f"waiting for {subject!r} in the list")
    select_message(subject)
    say(f"{phase}: the new message shows in the list")


def show_contact(tag):
    def account_book():
        cells = [
            cell
            for cell in descendants(evolution(), "table cell")
            if cell.name == BOOK and cell.getState().contains(pyatspi.STATE_SHOWING)
        ]
        return cells[-1] if cells else None

    wait_or_asked(account_book, "waiting for the address book of the account")
    account_book().queryComponent().grabFocus()
    name = f"Contact {tag}"
    wait_or_asked(lambda: _label(name), f"waiting for {name!r}")
    say(f"{PHASE[0]}: {name!r} shows")


def _label(name):
    for node in descendants(evolution(), "label"):
        if node.name == name and node.getState().contains(pyatspi.STATE_SHOWING):
            return node
    return None


def show_event(tag):
    prefix = f"Calendar Event: Summary is Event {tag}"

    def event():
        for node in descendants(evolution(), "Calendar Event"):
            if (node.name or "").startswith(prefix) and node.getState().contains(
                pyatspi.STATE_SHOWING
            ):
                return node
        return None

    wait_or_asked(event, f"waiting for the event {tag!r}")
    say(f"{PHASE[0]}: the event {tag!r} shows")


def no_question_for_a_while():
    """Fail if a password question comes some seconds after the data shows."""
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if password_question() is not None:
            screenshot(f"{PHASE[0].replace(' ', '-')}-late-password-question")
            raise ScenarioFailure(f"{PHASE[0]}: a password question after the data showed")
        time.sleep(1)


def use_the_account(phase, first=False):
    """Start mail, contacts and calendar, and show the new data of `phase`."""
    PHASE[0] = phase
    tag = add_on_server(phase)
    mark = log_mark()
    start("mail")
    if first:
        authenticate(PASSWORD, remember=True, label="authentication-request")
    show_mail(phase)
    no_question_for_a_while()
    screenshot(f"{phase.replace(' ', '-')}-mail")
    quit_all()
    start("contacts")
    show_contact(tag)
    no_question_for_a_while()
    quit_all()
    start("calendar")
    show_event(tag)
    no_question_for_a_while()
    screenshot(f"{phase.replace(' ', '-')}-calendar")
    quit_all()
    lines = our_warnings(mark)
    say(f"{phase}: {len(lines)} warning or error lines of evolution-jmap")
    for line in lines[:8]:
        say(f"  {line}")
    return lines


def setup():
    install_old()
    write_collection_mail_account(ACCOUNT, user=USER)
    path = os.path.join(SOURCES, "collection-mail.source")
    with open(path, encoding="utf-8") as source:
        text = source.read()
    text = text.replace("ContactsEnabled=false", "ContactsEnabled=true")
    text = text.replace("CalendarEnabled=false", "CalendarEnabled=true")
    with open(path, "w", encoding="utf-8") as source:
        source.write(text)
    # A mock with --basic refuses a call with no password, so wait for its port.
    wait_for(_mock_reachable, "jmap-mockd to accept connections", timeout=30)
    jmap = server()
    jmap.create("AddressBook", {"name": BOOK, "isDefault": True})
    jmap.create("Calendar", {"name": "Personal", "isDefault": True})
    say(f"setup: collection account of {USER} with a password, mail, contacts and calendars")


def run():
    use_the_account("old", first=True)
    install_new()
    lines = use_the_account("new")
    if lines:
        raise ScenarioFailure("the new version logs warnings or errors:\n" + "\n".join(lines[:8]))
    install_old()
    use_the_account("old again")
    if "new" in HUNG_QUITS:
        raise ScenarioFailure("the new version did not exit after File/Quit")


main(setup, run, mock_args=("--basic", f"{USER}:{PASSWORD}"))
