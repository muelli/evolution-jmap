# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: share one mail folder on the Sharing page of the account editor.

1. Alice selects the mail folder "Shared Projects". The status bar says that
   it is not shared.
2. She adds bob with Read-only access. Only that mailbox gets bob in
   `shareWith`, with `mayReadItems` and without `mayAddItems`.
3. She changes the share to Read and write. The server adds `mayAddItems`
   and `mayRemoveItems`.
4. She removes the share. The server has no share left.

The mailbox "Private Notes" stays unshared in all steps. After each step,
bob reads the mailboxes of Alice on the server and sees only what is shared
with him. On the mock, bob uses the token of `--bearer-identity`.
"""

from scenario import (
    LIVE_PASSWORD,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    authenticate,
    click_at,
    click_button,
    descendants,
    do_action,
    evolution,
    expect_no_errors,
    find,
    folder_tree,
    live_state,
    main,
    pyatspi,
    say,
    screenshot,
    select_folder,
    set_text,
    text_of,
    wait_for,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP scenario mail"
EDITOR = "Account Editor"
PAGE = "Sharing"
MENU_KEY = 0xFF67

NO_SHARES = "Not shared with anyone yet."
PRINCIPAL = "bob@example.com"
ADD_DIALOG = "Add Share"
CHANGE_DIALOG = "Change Share"
READ_ONLY_ROW = 0
READ_WRITE_ROW = 1
READ_ONLY_NAME = "Read-only"
READ_WRITE_NAME = "Read and write"
BOB_TOKEN = "bob-token"

SHARED_NAME = "Shared Projects"
PRIVATE_NAME = "Private Notes"


def _server():
    if LIVE_USER:
        return Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)
    return Jmap()


def _bob(account_id):
    """Return a client that acts as bob on the account `account_id` of Alice."""
    if LIVE_USER:
        state = live_state()
        return Jmap(
            user=state.get("logins", {}).get("bob", f"bob@{state['domain']}"),
            password=state["passwords"]["bob"],
            rebase=True,
            account_id=account_id,
        )
    return Jmap(account_id=account_id, bearer=BOB_TOKEN)


def bob_access(bob, mailbox_id):
    """Return "read", "write" or None: what bob may do in one mailbox of Alice."""
    try:
        found = bob.call("Mailbox/get", {"ids": [mailbox_id]})["list"]
    except ScenarioFailure:
        return None
    rights = found[0].get("myRights") if found else None
    if not rights or not rights.get("mayReadItems"):
        return None
    return "write" if rights.get("mayAddItems") else "read"


def expect_bob_sees(bob, expected):
    for mailbox_id, access in expected.items():
        wait_for(
            lambda mailbox_id=mailbox_id, access=access: bob_access(bob, mailbox_id) == access,
            f"bob has {access!r} access to mailbox {mailbox_id}",
        )
    say(f"bob sees: {list(expected.values())}")


def shared_with(server, mailbox_id, principal):
    found = server.get("Mailbox", mailbox_id, properties=["shareWith"])
    if found is None:
        raise ScenarioFailure(f"the server has no mailbox {mailbox_id}")
    return (found.get("shareWith") or {}).get(principal)


def setup():
    if LIVE_USER:
        write_collection_mail_account(ACCOUNT, user=LIVE_USER)
    else:
        write_collection_mail_account(ACCOUNT)
    server = _server()
    shared = server.create_mailbox(SHARED_NAME)
    private = server.create_mailbox(PRIVATE_NAME)
    say(f"setup: created mailboxes {shared} and {private}")


def open_page():
    """Open the account editor of ACCOUNT on the Sharing page."""
    select_folder(ACCOUNT, "Inbox")
    cell = wait_for(
        lambda: find(folder_tree(), "table cell", ACCOUNT),
        f"{ACCOUNT!r} in the folder tree",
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
    say(f"opened the {PAGE!r} page")
    return editor


def add_button(editor):
    add = wait_for(lambda: find(editor, "push button", "Add…", showing=True), "the Add button")
    wait_for(lambda: add.getState().contains(pyatspi.STATE_SENSITIVE), "the Sharing page loaded")
    return add


def selected_item_name(combo):
    selection = combo.querySelection()
    if selection.nSelectedChildren < 1:
        return ""
    return selection.getSelectedChild(0).name


def select_item(editor, target_name):
    combos = [
        c for c in descendants(editor, "combo box") if c.getState().contains(pyatspi.STATE_SHOWING)
    ]
    if not combos:
        raise ScenarioFailure("no showing item combo box on the Sharing page")
    combo = combos[0]
    menu = find(combo, "menu")
    names = [menu.getChildAtIndex(i).name for i in range(menu.childCount)] if menu else []
    if target_name not in names:
        raise ScenarioFailure(f"{target_name!r} not in combo items: {names!r}")
    combo.querySelection().selectChild(names.index(target_name))
    wait_for(lambda: selected_item_name(combo) == target_name, f"combo shows {target_name!r}")


def choose_access(dialog, row, name):
    access_combo = wait_for(lambda: find(dialog, "combo box"), "the access combo")
    access_combo.querySelection().selectChild(row)
    wait_for(lambda: selected_item_name(access_combo) == name, f"access combo shows {name!r}")


def focus_row(editor, principal_display):
    row = wait_for(
        lambda: find(editor, "table cell", principal_display),
        f"{principal_display!r} listed",
    )
    row.queryComponent().grabFocus()


def sensitive_button(editor, name):
    button = wait_for(
        lambda: find(editor, "push button", name, showing=True), f"the {name!r} button"
    )
    wait_for(lambda: button.getState().contains(pyatspi.STATE_SENSITIVE), f"{name!r} sensitive")
    return button


def run():
    principal = PRINCIPAL
    if LIVE_USER:
        authenticate(LIVE_PASSWORD, remember=True, label="authentication-request")
        principal = live_state()["accounts"]["bob"]
    server = _server()
    principal_id = principal if LIVE_USER else server.resolve_principal_id(principal)
    principal_display = server.principal_display(principal_id)
    shared_id = server.mailboxes()[SHARED_NAME]["id"]
    private_id = server.mailboxes()[PRIVATE_NAME]["id"]
    bob = _bob(server.account_id)
    expect_bob_sees(bob, {shared_id: None, private_id: None})

    # 1. Select the mail folder.
    editor = open_page()
    add_button(editor)
    select_item(editor, f"Mail Folder: {SHARED_NAME}")
    wait_for(lambda: find(editor, "status bar", NO_SHARES), "the empty status bar")
    screenshot("mail-folder-sharing-loaded")

    # 2. Add bob with Read-only access.
    click_at(add_button(editor))
    dialog = wait_for(lambda: window(ADD_DIALOG), "the Add Share dialog")
    set_text(wait_for(lambda: find(dialog, "text"), "the person entry"), principal)
    choose_access(dialog, READ_ONLY_ROW, READ_ONLY_NAME)
    click_button(dialog, "Add")
    wait_for(lambda: window(ADD_DIALOG) is None, "the Add Share dialog closes")
    wait_for(lambda: find(editor, "table cell", READ_ONLY_NAME), f"{READ_ONLY_NAME!r} listed")
    screenshot("mail-folder-sharing-added")
    rights = wait_for(
        lambda: shared_with(server, shared_id, principal_id),
        f"{principal_id!r} in the shareWith of {SHARED_NAME!r}",
    )
    if not rights.get("mayReadItems") or rights.get("mayAddItems"):
        raise ScenarioFailure(f"the share is not Read-only: {rights}")
    if shared_with(server, private_id, principal_id) is not None:
        raise ScenarioFailure(f"{PRIVATE_NAME!r} was shared too")
    say(f"server: {SHARED_NAME!r} shared Read-only ({rights})")
    expect_bob_sees(bob, {shared_id: "read", private_id: None})

    # 3. Change the share to Read and write.
    focus_row(editor, principal_display)
    click_at(sensitive_button(editor, "Change…"))
    dialog = wait_for(lambda: window(CHANGE_DIALOG), "the Change Share dialog")
    entry = wait_for(lambda: find(dialog, "text"), "the person entry")
    if text_of(entry) != principal_display:
        raise ScenarioFailure(f"the Change dialog shows {text_of(entry)!r}")
    choose_access(dialog, READ_WRITE_ROW, READ_WRITE_NAME)
    click_button(dialog, "Change")
    wait_for(lambda: window(CHANGE_DIALOG) is None, "the Change Share dialog closes")
    wait_for(lambda: find(editor, "table cell", READ_WRITE_NAME), f"{READ_WRITE_NAME!r} listed")
    rights = wait_for(
        lambda: (
            r
            if (r := shared_with(server, shared_id, principal_id)) and r.get("mayAddItems")
            else None
        ),
        f"{SHARED_NAME!r} changed to Read and write",
    )
    if not rights.get("mayRemoveItems"):
        raise ScenarioFailure(f"Read and write has no mayRemoveItems: {rights}")
    say(f"server: {SHARED_NAME!r} changed to Read and write ({rights})")
    expect_bob_sees(bob, {shared_id: "write", private_id: None})

    # 4. Remove the share.
    focus_row(editor, principal_display)
    do_action(sensitive_button(editor, "Remove"))
    wait_for(lambda: find(editor, "status bar", NO_SHARES), "no share after Remove")
    wait_for(
        lambda: shared_with(server, shared_id, principal_id) is None,
        f"the shareWith of {SHARED_NAME!r} cleared",
    )
    screenshot("mail-folder-sharing-removed")
    say(f"server: {SHARED_NAME!r} share removed")
    expect_bob_sees(bob, {shared_id: None, private_id: None})

    cancel = wait_for(
        lambda: find(editor, "push button", "Cancel", showing=True), "the editor Cancel button"
    )
    do_action(cancel)
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")
    expect_no_errors()


main(setup, run, mock_args=("--bearer-identity", f"{BOB_TOKEN}:{PRINCIPAL}"))
