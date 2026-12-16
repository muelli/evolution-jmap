# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: turn the vacation notice on and off, and click OK at once.

The server keeps one active Sieve script. The notice of the server is a
Sieve script that it manages (`--sieve-vacation-script`), so an enabled
notice deactivates the script of the user. The server holds each
VacationResponse/set for SAVE_DELAY_MS, so the save is still in flight
when Alice clicks OK.

1. The server has the script "my-rules" active and a notice that is off.
2. Alice turns the notice on and clicks OK at once, with no wait for the
   page. While the save runs, Cancel is not sensitive and Escape does not
   close the editor. The editor closes when the save ends. The server has
   the notice on, with its subject and message, and the script of the
   server is active.
3. Alice turns the notice off and clicks OK at once, with the same checks.
   The server has the notice off, and "my-rules" is active again.
4. Evolution is still there and the log has no errors.
"""

import json
import time
import urllib.request

from scenario import (
    Jmap,
    ScenarioFailure,
    click_button,
    do_action,
    evolution,
    expect_no_errors,
    find,
    folder_tree,
    is_showing,
    main,
    pyatspi,
    say,
    screenshot,
    select_folder,
    wait_for,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP scenario mail"
VACATION_CAPABILITY = "urn:ietf:params:jmap:vacationresponse"
SIEVE_CAPABILITY = "urn:ietf:params:jmap:sieve"
EDITOR = "Account Editor"
PAGE = "Vacation Responder"
CHECK_BOX = "Send automatic replies"
SUBJECT = "Out of office"
BODY = "I am away this week."
USER_SCRIPT = "my-rules"
SERVER_SCRIPT = "vacation"
SAVE_DELAY_MS = 4000
# The X keysyms of the Menu key and of Escape.
MENU_KEY = 0xFF67
ESCAPE_KEY = 0xFF1B


def vacation(server):
    result = server.call(
        "VacationResponse/get", {"ids": ["singleton"]}, extra_using=(VACATION_CAPABILITY,)
    )
    return result["list"][0]


def active_scripts(server):
    scripts = server.call("SieveScript/get", {"ids": None}, extra_using=(SIEVE_CAPABILITY,))
    return sorted(item["name"] for item in scripts["list"] if item.get("isActive"))


def upload(server, text):
    with urllib.request.urlopen(f"{server.url}/.well-known/jmap", timeout=5) as response:
        session = json.load(response)
    url = session["uploadUrl"].replace("{accountId}", server.account_id)
    request = urllib.request.Request(
        url, data=text.encode(), headers={"Content-Type": "application/sieve"}, method="POST"
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)["blobId"]


def setup():
    write_collection_mail_account(ACCOUNT)
    server = Jmap()
    created = server.call(
        "SieveScript/set",
        {
            "create": {"s": {"name": USER_SCRIPT, "blobId": upload(server, "keep;\n")}},
            "onSuccessActivateScript": "#s",
        },
        extra_using=(SIEVE_CAPABILITY,),
    )
    if "s" not in (created.get("created") or {}):
        raise ScenarioFailure(f"the mock refused the script: {created}")
    patch = {"isEnabled": False, "subject": SUBJECT, "textBody": BODY}
    updated = server.call(
        "VacationResponse/set",
        {"update": {"singleton": patch}},
        extra_using=(VACATION_CAPABILITY,),
    )
    if "singleton" not in (updated.get("updated") or {}):
        raise ScenarioFailure(f"the mock refused the autoresponder: {updated}")
    if active_scripts(server) != [USER_SCRIPT]:
        raise ScenarioFailure(f"active scripts after setup: {active_scripts(server)}")
    say(f"setup: {USER_SCRIPT!r} active, the notice is off")


def open_page():
    """Open the account editor of ACCOUNT on the vacation page; return the check box."""
    select_folder(ACCOUNT, "Inbox")
    cell = wait_for(
        lambda: find(folder_tree(), "table cell", ACCOUNT), f"{ACCOUNT!r} in the folder tree"
    )
    cell.queryComponent().grabFocus()
    pyatspi.Registry.generateKeyboardEvent(MENU_KEY, None, pyatspi.KEY_SYM)
    entry = wait_for(
        lambda: find(evolution(), "menu item", "Properties", showing=True),
        "the Properties item of the account menu",
    )
    do_action(entry)
    editor = wait_for(lambda: window(EDITOR), "the account editor")
    entry = wait_for(lambda: find(editor, "radio button", PAGE), f"the {PAGE!r} sidebar entry")
    do_action(entry)
    check_box = wait_for(
        lambda: (lambda node: node if node is not None and is_showing(node) else None)(
            find(editor, "check box", CHECK_BOX)
        ),
        f"the {PAGE!r} page",
    )
    wait_for(
        lambda: check_box.getState().contains(pyatspi.STATE_SENSITIVE),
        "the check box sensitive (the load is done)",
    )
    return editor, check_box


def toggle_and_ok(editor, check_box, label):
    """Toggle the notice, click OK with no wait, and try to close the editor."""
    do_action(check_box)
    click_button(editor, "OK")
    start = time.monotonic()
    say(f"{label}, then OK at once")
    cancel = find(editor, "push button", "Cancel", showing=True)
    wait_for(
        lambda: not cancel.getState().contains(pyatspi.STATE_SENSITIVE),
        "Cancel not sensitive during the save",
    )
    pyatspi.Registry.generateKeyboardEvent(ESCAPE_KEY, None, pyatspi.KEY_SYM)
    time.sleep(0.5)
    if window(EDITOR) is None:
        raise ScenarioFailure("Escape closed the account editor during the save")
    if time.monotonic() - start >= SAVE_DELAY_MS / 1000:
        raise ScenarioFailure("the checks during the save took longer than the save")
    say("during the save: Cancel is not sensitive, Escape does not close the editor")
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")
    say(f"the account editor closed after {time.monotonic() - start:.1f} s")


def run():
    server = Jmap()

    # 2. On, then OK at once.
    editor, check_box = open_page()
    if check_box.getState().contains(pyatspi.STATE_CHECKED):
        raise ScenarioFailure("the check box is on, but the notice is off")
    toggle_and_ok(editor, check_box, "turned the notice on")
    stored = wait_for(
        lambda: (lambda value: value if value.get("isEnabled") else None)(vacation(server)),
        "the notice on at the server",
    )
    if stored.get("subject") != SUBJECT or stored.get("textBody") != BODY:
        raise ScenarioFailure(f"the notice lost its text: {stored}")
    wait_for(
        lambda: active_scripts(server) == [SERVER_SCRIPT],
        f"only {SERVER_SCRIPT!r} active at the server",
    )
    say(f"server: the notice is on with {SUBJECT!r}; {SERVER_SCRIPT!r} is active")
    screenshot("vacation-on")

    # 3. Off, then OK at once.
    editor, check_box = open_page()
    if not check_box.getState().contains(pyatspi.STATE_CHECKED):
        raise ScenarioFailure("the check box is off, but the notice is on")
    toggle_and_ok(editor, check_box, "turned the notice off")
    wait_for(
        lambda: not vacation(server).get("isEnabled"),
        "the notice off at the server",
    )
    wait_for(
        lambda: active_scripts(server) == [USER_SCRIPT],
        f"{USER_SCRIPT!r} active again at the server",
    )
    say(f"server: the notice is off; {USER_SCRIPT!r} is active again")

    # 4. Evolution is still there.
    if evolution() is None:
        raise ScenarioFailure("Evolution is gone")
    screenshot("vacation-off")
    expect_no_errors()


main(
    setup,
    run,
    mock_args=(
        "--sieve-vacation-script",
        "--delay-method",
        f"VacationResponse/set:{SAVE_DELAY_MS}",
    ),
)
