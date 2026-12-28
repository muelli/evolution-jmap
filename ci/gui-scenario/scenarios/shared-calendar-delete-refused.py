# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a delete that the server refuses gives one warning.

The registry sends the delete at the end of the undo window. The steps:

1. Delete a shared calendar. The info bar with Undo shows.
2. The owner takes the right to delete away. At the end of the window the
   server refuses the delete.
3. The calendar shows again, and a warning names the calendar and the reason.
   The server still has the calendar.
4. Start Evolution again. The calendar shows, and the warning does not.
"""

import time

from scenario import (
    Jmap,
    ScenarioFailure,
    confirm,
    expect_log,
    info_bar,
    info_bar_texts,
    main,
    menu_item,
    restart_evolution,
    say,
    screenshot,
    select_source,
    source_cell,
    wait_for,
)
from shared_delete import (
    CALENDAR,
    DESTROY_TIMEOUT,
    MOCK_ARGS,
    SHARED_ACCOUNT,
    SHARED_NAME,
    WINDOW,
    setup,
)

DISPLAY = f"{SHARED_NAME}: {CALENDAR.collection}"
DELETED = f'{CALENDAR.label} "{DISPLAY}" is deleted.'
WARNING = f'{CALENDAR.label} "{DISPLAY}" could not be deleted.'


def run():
    shared = Jmap(account_id=SHARED_ACCOUNT)
    calendar_id = next(i for i, n in shared.names("Calendar").items() if n == CALENDAR.collection)

    select_source(DISPLAY)
    menu_item(CALENDAR.menu)
    confirm("Delete From Server", "delete-confirmation")
    wait_for(lambda: info_bar(DELETED), f"the info bar {DELETED!r}")
    wait_for(lambda: source_cell(DISPLAY) is None, f"{DISPLAY!r} hidden in the source selector")
    shared.update("Calendar", calendar_id, {"myRights": {**CALENDAR.rights, "mayDelete": False}})
    say("server: the user may not delete the calendar any more")

    bar = wait_for(lambda: info_bar(WARNING), "the warning", timeout=WINDOW + DESTROY_TIMEOUT)
    texts = info_bar_texts(bar)
    say(f"warning: {texts}")
    screenshot("warning")
    if not any("you do not have write access to this calendar" in text for text in texts):
        raise ScenarioFailure(f"the warning does not have the reason of the server: {texts}")
    wait_for(lambda: source_cell(DISPLAY), f"{DISPLAY!r} shown again in the source selector")
    if calendar_id not in shared.names("Calendar"):
        raise ScenarioFailure("the server destroyed the calendar")
    expect_log("the collection cannot be deleted", "the refusal", log="dbus.log")

    restart_evolution("calendar")
    wait_for(lambda: source_cell(DISPLAY), f"{DISPLAY!r} after the restart")
    # The warning of a stored reason comes at the start of the view.
    time.sleep(5)
    screenshot("after-restart")
    if info_bar(WARNING):
        raise ScenarioFailure("the warning came a second time")
    say("no second warning after a restart")


main(lambda: setup(CALENDAR), run, component="calendar", mock_args=MOCK_ARGS)
