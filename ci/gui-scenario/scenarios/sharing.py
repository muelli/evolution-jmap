# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: the Sharing page of the account editor for address books and calendars.

1. The page loads with no share on the first address book: the status bar says so.
2. Alice clicks Add, enters bob's address with Read-only access, and confirms.
   Only the selected address book gets bob in `shareWith`; other address books
   and calendars stay unshared.
3. Alice selects the row and clicks Change. The dialog opens with the person
   fixed and insensitive, and Read-only selected. She changes access to
   Read and write and confirms; the server's `shareWith` updates to `mayWrite`.
4. Alice switches the collection selector to a calendar, adds bob with
   Read and write access, then removes that share. The address book share
   stays intact.
5. Alice switches back to the address book and removes bob's share. Both the
   page and the server show no shares left.
6. Alice adds bob to the calendar with Read-only access and closes the
   account editor at once, while the server still holds the save
   (`--delay-method Calendar/set`). The editor closes before the save ends.
   The share arrives at the server, Evolution still runs, and the Sharing
   page shows the share when Alice opens it again.

After each step, bob reads the address books and the calendar of Alice on
the server. He sees only what is shared with him, with the rights of the
share. On the mock, bob uses the token of `--bearer-identity`.
"""

import time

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
SAVE_DELAY_MS = 3000

BOOK_A_NAME = "Alpha Contacts"
BOOK_B_NAME = "Beta Contacts"
CAL_NAME = "Work Calendar"


def _server():
    if LIVE_USER:
        return Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)
    return Jmap()


def _bob(account_id):
    """Return a client that acts as bob on the account `account_id` of Alice."""
    if LIVE_USER:
        state = live_state()
        return Jmap(
            user=f"bob@{state['domain']}",
            password=state["passwords"]["bob"],
            rebase=True,
            account_id=account_id,
        )
    return Jmap(account_id=account_id, bearer=BOB_TOKEN)


def rights_of_bob(bob, type_name, object_id):
    """Return `myRights` of bob on one object, or None if bob cannot see it."""
    try:
        found = bob.call(f"{type_name}/get", {"ids": [object_id]})["list"]
    except ScenarioFailure:
        return None
    return found[0].get("myRights") if found else None


def expect_bob_sees(bob, expected):
    """Wait until bob has `expected` access ("read", "write" or None) on each object."""
    for (type_name, object_id), access in expected.items():
        write_key = "mayWrite" if type_name == "AddressBook" else "mayWriteAll"
        read_key = "mayRead" if type_name == "AddressBook" else "mayReadItems"

        def matches(type_name=type_name, object_id=object_id, access=access):
            rights = rights_of_bob(bob, type_name, object_id)
            if access is None:
                return rights is None
            if rights is None or not rights.get(read_key):
                return False
            return bool(rights.get(write_key)) == (access == "write")

        wait_for(matches, f"bob has {access!r} access to {type_name} {object_id}")
    say(f"bob sees: {list(expected.values())}")


def setup():
    if LIVE_USER:
        write_collection_mail_account(ACCOUNT, user=LIVE_USER)
    else:
        write_collection_mail_account(ACCOUNT)
    server = _server()
    book_a = server.create("AddressBook", {"name": BOOK_A_NAME})
    book_b = server.create("AddressBook", {"name": BOOK_B_NAME})
    cal_id = server.create("Calendar", {"name": CAL_NAME})
    if LIVE_USER:
        for existing_id in server.names("Calendar"):
            server.update("Calendar", existing_id, {"shareWith": {}})
        for existing_id in server.names("AddressBook"):
            server.update("AddressBook", existing_id, {"shareWith": {}})
    say(f"setup: created books {book_a}, {book_b} and calendar {cal_id}")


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
    entry = wait_for(
        lambda: find(editor, "radio button", PAGE),
        f"the {PAGE!r} sidebar entry",
    )
    do_action(entry)
    say(f"opened the {PAGE!r} page")
    return editor


def loaded(editor):
    """Wait until the Sharing page has loaded and return the Add button."""
    add = wait_for(
        lambda: find(editor, "push button", "Add…", showing=True),
        "a showing Add button",
    )
    wait_for(
        lambda: add.getState().contains(pyatspi.STATE_SENSITIVE),
        "the Sharing page loaded",
    )
    return add


def close_with_cancel(editor):
    cancel = wait_for(
        lambda: find(editor, "push button", "Cancel", showing=True),
        "the editor Cancel button",
    )
    do_action(cancel)
    wait_for(lambda: window(EDITOR) is None, "the account editor closes")


def selected_item_name(combo):
    selection = combo.querySelection()
    if selection.nSelectedChildren < 1:
        return ""
    return selection.getSelectedChild(0).name


def select_combo_by_name(combo, target_name):
    menu = find(combo, "menu")
    if menu is None:
        raise ScenarioFailure(f"combo has no menu child when selecting {target_name!r}")
    for index in range(menu.childCount):
        item = menu.getChildAtIndex(index)
        if item.name == target_name:
            combo.querySelection().selectChild(index)
            wait_for(
                lambda: selected_item_name(combo) == target_name,
                f"combo shows {target_name!r}",
            )
            return
    names = [menu.getChildAtIndex(i).name for i in range(menu.childCount)]
    raise ScenarioFailure(f"{target_name!r} not in combo items: {names!r}")


def collection_combo(editor):
    combos = [
        c
        for c in descendants(editor, "combo box")
        if c.getState().contains(pyatspi.STATE_SHOWING)
    ]
    if not combos:
        raise ScenarioFailure("no showing collection combo box on the Sharing page")
    return combos[0]


def shared_with(server, type_name, object_id, principal):
    found = server.get(type_name, object_id, properties=["shareWith"])
    if found is None:
        raise ScenarioFailure(f"the server has no {type_name} {object_id}")
    return (found.get("shareWith") or {}).get(principal)


def find_by_name(mapping, wanted_name, type_name):
    for object_id, name in mapping.items():
        if name == wanted_name:
            return object_id
    raise ScenarioFailure(f"{type_name} {wanted_name!r} not found in {mapping!r}")


def run():
    principal = PRINCIPAL
    if LIVE_USER:
        authenticate(LIVE_PASSWORD, remember=True, label="authentication-request")
        principal = live_state()["accounts"]["bob"]
    server = _server()
    principal_id = principal if LIVE_USER else server.resolve_principal_id(principal)
    principal_display = server.principal_display(principal_id)

    books = server.names("AddressBook")
    calendars = server.names("Calendar")
    book_a_id = find_by_name(books, BOOK_A_NAME, "AddressBook")
    book_b_id = find_by_name(books, BOOK_B_NAME, "AddressBook")
    cal_id = find_by_name(calendars, CAL_NAME, "Calendar")
    bob = _bob(server.account_id)
    book_a = ("AddressBook", book_a_id)
    book_b = ("AddressBook", book_b_id)
    calendar = ("Calendar", cal_id)
    expect_bob_sees(bob, {book_a: None, book_b: None, calendar: None})

    # 1. Open Sharing page and select Alpha Contacts.
    editor = open_page()
    loaded(editor)
    combo = collection_combo(editor)
    select_combo_by_name(combo, f"Address Book: {BOOK_A_NAME}")
    wait_for(lambda: find(editor, "status bar", NO_SHARES), "the empty status bar")
    screenshot("sharing-loaded")

    # 2. Add a Read-only share on Alpha Contacts.
    add = loaded(editor)
    click_at(add)
    dialog = wait_for(lambda: window(ADD_DIALOG), "the Add Share dialog")
    entry = wait_for(lambda: find(dialog, "text"), "the person entry")
    set_text(entry, principal)
    access_combo = wait_for(lambda: find(dialog, "combo box"), "the access combo")
    access_combo.querySelection().selectChild(READ_ONLY_ROW)
    wait_for(
        lambda: selected_item_name(access_combo) == READ_ONLY_NAME,
        f"access combo shows {READ_ONLY_NAME!r}",
    )
    screenshot("sharing-add-filled")
    click_button(dialog, "Add")
    wait_for(lambda: window(ADD_DIALOG) is None, "the Add Share dialog closes")
    wait_for(
        lambda: find(editor, "table cell", principal_display),
        f"{principal_display!r} listed",
    )
    wait_for(
        lambda: find(editor, "table cell", READ_ONLY_NAME),
        f"{READ_ONLY_NAME!r} listed",
    )
    screenshot("sharing-book-added")

    book_a_rights = wait_for(
        lambda: shared_with(server, "AddressBook", book_a_id, principal_id),
        f"{principal_id!r} in Alpha Contacts shareWith",
    )
    if not book_a_rights.get("mayRead") or book_a_rights.get("mayWrite"):
        raise ScenarioFailure(f"Alpha Contacts share is not Read-only: {book_a_rights}")
    if shared_with(server, "AddressBook", book_b_id, principal_id) is not None:
        raise ScenarioFailure("Beta Contacts was unexpectedly shared")
    if shared_with(server, "Calendar", cal_id, principal_id) is not None:
        raise ScenarioFailure("Work Calendar was unexpectedly shared")
    say("server: Alpha Contacts shared Read-only; Beta Contacts and Work Calendar untouched")
    expect_bob_sees(bob, {book_a: "read", book_b: None, calendar: None})

    # 3. Change Alpha Contacts share to Read and write.
    row = wait_for(
        lambda: find(editor, "table cell", principal_display),
        f"{principal_display!r} listed",
    )
    row.queryComponent().grabFocus()
    change = wait_for(
        lambda: find(editor, "push button", "Change…", showing=True),
        "the Change button",
    )
    wait_for(lambda: change.getState().contains(pyatspi.STATE_SENSITIVE), "Change sensitive")
    click_at(change)
    dialog = wait_for(lambda: window(CHANGE_DIALOG), "the Change Share dialog")
    entry = wait_for(lambda: find(dialog, "text"), "the person entry")
    if text_of(entry) != principal_display:
        raise ScenarioFailure(
            f"Change dialog person entry shows {text_of(entry)!r}, not {principal_display!r}"
        )
    if entry.getState().contains(pyatspi.STATE_SENSITIVE):
        raise ScenarioFailure("Change dialog person entry is editable")
    access_combo = wait_for(lambda: find(dialog, "combo box"), "the access combo")
    wait_for(
        lambda: selected_item_name(access_combo) == READ_ONLY_NAME,
        f"Change dialog starts at {READ_ONLY_NAME!r}",
    )
    access_combo.querySelection().selectChild(READ_WRITE_ROW)
    wait_for(
        lambda: selected_item_name(access_combo) == READ_WRITE_NAME,
        f"access combo shows {READ_WRITE_NAME!r}",
    )
    click_button(dialog, "Change")
    wait_for(lambda: window(CHANGE_DIALOG) is None, "the Change Share dialog closes")
    wait_for(
        lambda: find(editor, "table cell", READ_WRITE_NAME),
        f"{READ_WRITE_NAME!r} listed",
    )
    book_a_rights = wait_for(
        lambda: (
            r
            if (r := shared_with(server, "AddressBook", book_a_id, principal_id))
            and r.get("mayWrite")
            else None
        ),
        "Alpha Contacts updated to Read and write",
    )
    say(f"server: Alpha Contacts updated to Read and write ({book_a_rights})")
    expect_bob_sees(bob, {book_a: "write", book_b: None, calendar: None})

    # 4. Switch to Work Calendar, add Read and write, then remove it.
    select_combo_by_name(collection_combo(editor), f"Calendar: {CAL_NAME}")
    wait_for(lambda: find(editor, "status bar", NO_SHARES), "Work Calendar shows no shares")
    click_at(loaded(editor))
    dialog = wait_for(lambda: window(ADD_DIALOG), "the Add Share dialog for calendar")
    entry = wait_for(lambda: find(dialog, "text"), "the person entry")
    set_text(entry, principal)
    access_combo = wait_for(lambda: find(dialog, "combo box"), "the access combo")
    access_combo.querySelection().selectChild(READ_WRITE_ROW)
    wait_for(
        lambda: selected_item_name(access_combo) == READ_WRITE_NAME,
        f"access combo shows {READ_WRITE_NAME!r}",
    )
    click_button(dialog, "Add")
    wait_for(lambda: window(ADD_DIALOG) is None, "the Add Share dialog closes")
    wait_for(
        lambda: find(editor, "table cell", principal_display),
        f"{principal_display!r} listed on calendar",
    )
    cal_rights = wait_for(
        lambda: shared_with(server, "Calendar", cal_id, principal_id),
        f"{principal_id!r} in Work Calendar shareWith",
    )
    if not cal_rights.get("mayWriteAll"):
        raise ScenarioFailure(f"Work Calendar share is not Read and write: {cal_rights}")
    screenshot("sharing-calendar-added")
    expect_bob_sees(bob, {book_a: "write", calendar: "write"})

    row = wait_for(
        lambda: find(editor, "table cell", principal_display),
        f"{principal_display!r} listed on calendar",
    )
    row.queryComponent().grabFocus()
    remove = wait_for(
        lambda: find(editor, "push button", "Remove", showing=True),
        "the Remove button",
    )
    wait_for(lambda: remove.getState().contains(pyatspi.STATE_SENSITIVE), "Remove sensitive")
    do_action(remove)
    wait_for(lambda: find(editor, "status bar", NO_SHARES), "Work Calendar empty after remove")
    wait_for(
        lambda: shared_with(server, "Calendar", cal_id, principal_id) is None,
        "Work Calendar shareWith cleared",
    )
    if shared_with(server, "AddressBook", book_a_id, principal_id) is None:
        raise ScenarioFailure("removing Work Calendar share also removed Alpha Contacts share")
    say("server: Work Calendar share added and removed while Alpha Contacts stayed shared")
    expect_bob_sees(bob, {book_a: "write", calendar: None})

    # 5. Switch back to Alpha Contacts and remove its share.
    select_combo_by_name(collection_combo(editor), f"Address Book: {BOOK_A_NAME}")
    row = wait_for(
        lambda: find(editor, "table cell", principal_display),
        f"{principal_display!r} still listed on Alpha Contacts",
    )
    row.queryComponent().grabFocus()
    remove = wait_for(
        lambda: find(editor, "push button", "Remove", showing=True),
        "the Remove button",
    )
    wait_for(lambda: remove.getState().contains(pyatspi.STATE_SENSITIVE), "Remove sensitive")
    do_action(remove)
    wait_for(lambda: find(editor, "status bar", NO_SHARES), "Alpha Contacts empty after remove")
    wait_for(
        lambda: shared_with(server, "AddressBook", book_a_id, principal_id) is None,
        "Alpha Contacts shareWith cleared",
    )
    screenshot("sharing-removed")
    say("server: Alpha Contacts share removed")
    expect_bob_sees(bob, {book_a: None, book_b: None, calendar: None})

    # 6. Add a calendar share and close the editor while the save is in flight.
    select_combo_by_name(collection_combo(editor), f"Calendar: {CAL_NAME}")
    wait_for(lambda: find(editor, "status bar", NO_SHARES), "Work Calendar shows no shares")
    click_at(loaded(editor))
    dialog = wait_for(lambda: window(ADD_DIALOG), "the Add Share dialog for calendar")
    entry = wait_for(lambda: find(dialog, "text"), "the person entry")
    set_text(entry, principal)
    access_combo = wait_for(lambda: find(dialog, "combo box"), "the access combo")
    access_combo.querySelection().selectChild(READ_ONLY_ROW)
    wait_for(
        lambda: selected_item_name(access_combo) == READ_ONLY_NAME,
        f"access combo shows {READ_ONLY_NAME!r}",
    )
    click_button(dialog, "Add")
    start = time.monotonic()
    wait_for(lambda: window(ADD_DIALOG) is None, "the Add Share dialog closes")
    close_with_cancel(editor)
    closed_after = time.monotonic() - start
    if closed_after >= SAVE_DELAY_MS / 1000:
        raise ScenarioFailure(f"the editor closed after {closed_after:.1f} s, after the save")
    say(f"the account editor closed {closed_after:.1f} s after Add, with the save in flight")
    expect_bob_sees(bob, {book_a: None, calendar: "read"})
    time.sleep(1)
    if evolution() is None:
        raise ScenarioFailure("Evolution is gone after the save of a closed editor")

    editor = open_page()
    loaded(editor)
    select_combo_by_name(collection_combo(editor), f"Calendar: {CAL_NAME}")
    wait_for(
        lambda: find(editor, "table cell", principal_display),
        f"{principal_display!r} listed on the calendar after the editor opens again",
    )
    wait_for(
        lambda: find(editor, "table cell", READ_ONLY_NAME),
        f"{READ_ONLY_NAME!r} listed on the calendar",
    )
    screenshot("sharing-saved-after-close")
    say("the Sharing page shows the share that the closed editor saved")

    close_with_cancel(editor)
    expect_no_errors()


main(
    setup,
    run,
    mock_args=(
        "--bearer-identity",
        f"{BOB_TOKEN}:{PRINCIPAL}",
        "--delay-method",
        f"Calendar/set:{SAVE_DELAY_MS}",
    ),
)
