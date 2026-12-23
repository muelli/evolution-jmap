# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: "Mark as Junk" and "Not Junk" move a message.

1. Ctrl+J on a message in "Projects" moves it to the server's Junk mailbox.
2. Not Junk in the Junk folder moves it back to "Projects".
3. Not Junk on a message that the server filed in Junk moves it to the inbox.

Each move and its keywords go in one `Email/set`, because a server trains
its spam filter for each update. `mail-flags` has no Junk mailbox and covers
the case where only the keyword changes.
"""

from scenario import (
    Jmap,
    ScenarioFailure,
    confirm,
    expect_no_errors,
    find,
    log_count,
    main,
    menu_item,
    message_list,
    say,
    screenshot,
    select_folder,
    select_message,
    wait_for,
    write_standalone_mail_account,
)
from xtest import XK_j, ctrl_key

ACCOUNT = "JMAP scenario mail"
MARKED = "Welcome to jmap-mockd"
FILED_BY_SERVER = "Second message"
REFILED = 'jmap_mail_sync: refiling message .*uid="{}"'
KEYWORDS_ALONE = 'jmap_mail_sync: setting message keywords .*uid="{}"'
JUNK_KEYWORDS = {"$junk", "$notjunk"}


def setup():
    write_standalone_mail_account(ACCOUNT)
    server = Jmap()
    junk = server.create_mailbox("Junk", "junk")
    projects = server.create_mailbox("Projects")
    for subject, mailbox in ((MARKED, projects), (FILED_BY_SERVER, junk)):
        # No keyword says that these messages are junk or read.
        patch = {"mailboxIds": {mailbox: True}, "keywords": {}}
        server.update("Email", server.emails()[subject]["id"], patch)
    say("setup: one message in Projects, one that the server filed in Junk")


def shows(subject):
    return find(message_list(), "table cell", subject) is not None


def wait_moved(server, subject, mailbox, keyword):
    """Wait until the server has the message only in `mailbox`, with `keyword`."""
    wait_for(
        lambda: server.mailbox_of(subject) == {mailbox}, f"{subject!r} only in {mailbox}"
    )
    found = server.keywords_of(subject) & JUNK_KEYWORDS
    if found != {keyword}:
        raise ScenarioFailure(f"{subject!r} has {found}, not only {keyword!r}")
    say(f"server: {subject!r} is in {mailbox} with {keyword}")


def expect_refiled(uid, times):
    """Check that `times` updates moved the message, and no other one marked it."""
    found = log_count(REFILED.format(uid))
    if found != times:
        raise ScenarioFailure(f"{found} updates moved {uid}, not {times}")
    say(f"log: {times} updates moved {uid}")


def run():
    server = Jmap()
    boxes = {name: mailbox["id"] for name, mailbox in server.mailboxes().items()}
    inbox, junk, projects = server.mailbox_id("inbox"), boxes["Junk"], boxes["Projects"]
    marked_id = server.emails()[MARKED]["id"]
    filed_id = server.emails()[FILED_BY_SERVER]["id"]

    select_folder(ACCOUNT, "Projects")
    select_message(MARKED)
    # The read mark goes to the server first, so that it does not mix with the next update.
    menu_item("Message/Mark As/Read")
    wait_for(lambda: "$seen" in server.keywords_of(MARKED), f"{MARKED!r} read")
    before = log_count(KEYWORDS_ALONE.format(marked_id))
    ctrl_key(XK_j)
    confirm("Mark as Junk", "mark-as-junk")
    wait_moved(server, MARKED, junk, "$junk")
    expect_refiled(marked_id, 1)
    wait_for(lambda: not shows(MARKED), f"{MARKED!r} gone from Projects")

    select_folder(ACCOUNT, "Junk")
    select_message(MARKED)
    screenshot("in-junk")
    menu_item("Message/Mark As/Not Junk")
    wait_moved(server, MARKED, projects, "$notjunk")
    expect_refiled(marked_id, 2)
    if log_count(KEYWORDS_ALONE.format(marked_id)) != before:
        raise ScenarioFailure("a second update changed only the keywords")
    wait_for(lambda: not shows(MARKED), f"{MARKED!r} gone from Junk")

    select_message(FILED_BY_SERVER)
    menu_item("Message/Mark As/Not Junk")
    wait_moved(server, FILED_BY_SERVER, inbox, "$notjunk")
    expect_refiled(filed_id, 1)
    wait_for(lambda: not shows(FILED_BY_SERVER), f"{FILED_BY_SERVER!r} gone from Junk")
    screenshot("junk-empty")

    select_folder(ACCOUNT, "Inbox")
    wait_for(lambda: shows(FILED_BY_SERVER), f"{FILED_BY_SERVER!r} in the inbox")
    select_folder(ACCOUNT, "Projects")
    wait_for(lambda: shows(MARKED), f"{MARKED!r} in Projects again")
    screenshot("back-in-projects")
    expect_no_errors()


main(setup, run)
