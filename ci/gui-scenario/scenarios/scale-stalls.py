# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: main-loop stalls of Evolution on a large account on a real server.

Run it with run.sh --live against an account with many mailboxes and a large
Inbox. Evolution runs with the main-loop stall watchdog
(EVOLUTION_JMAP_STALL_MS). The scenario does the steps of a user, one at a
time, and gives each stall of the watchdog to the step that was active:

  folder-tree   the account shows each mailbox of the server
  first-open    the Inbox shows each of its messages (the first sync)
  scroll        End, Home and Page Down in the message list
  switch        open other folders, then the Inbox again
  search        a subject search in the search bar, then clear it
  quit          File/Quit

The results are in scale-stalls.json: the time of each step, and for each
step the count of stalls, the longest stall and the stacks of the stalls
over the limit. The scenario fails when a stall in jmap code is longer than
GUI_SCENARIO_SCALE_STALL_FAIL_MS (default 1000).

Settings, from the environment:
  GUI_SCENARIO_SCALE_STALL_FAIL_MS  a longer stall in jmap code fails the run
  GUI_SCENARIO_SCALE_SWITCHES       the count of other folders to open (default 10)
  GUI_SCENARIO_SCALE_SEARCH         the text of the subject search; it must match fewer
                                    mails than the Inbox has (default "scale")
  GUI_SCENARIO_SEED                 the seed for the choice of folders
"""

import json
import os
import random
import re
import time

import pyatspi

from scenario import (
    ARTIFACTS,
    LIVE_PASSWORD,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    authenticate,
    descendants,
    evolution,
    folder_cells,
    main,
    menu_item,
    message_list,
    say,
    screenshot,
    select_folder,
    set_text,
    wait_for,
    write_standalone_mail_account,
)
from soak_stalls import stalls

ACCOUNT = "JMAP scale"
KEY = "scale"
STALL_FAIL_MS = int(os.environ.get("GUI_SCENARIO_SCALE_STALL_FAIL_MS") or "1000")
SWITCHES = int(os.environ.get("GUI_SCENARIO_SCALE_SWITCHES") or "10")
SEARCH = os.environ.get("GUI_SCENARIO_SCALE_SEARCH") or "scale"
SEED = int(os.environ.get("GUI_SCENARIO_SEED") or "20261207")
EVOLUTION_LOG = os.path.join(ARTIFACTS, "evolution.log")
SERVICE_LOG = os.path.join(ARTIFACTS, "dbus.log")
SUMMARY = os.path.join(ARTIFACTS, "scale-stalls.json")
KEYSYMS = {"Home": 0xFF50, "Page_Down": 0xFF56, "End": 0xFF57, "Return": 0xFF0D}
# A large folder takes minutes for its first sync on a slow server.
SYNC_TIMEOUT = 900
PAGE = 500


class LogTail:
    """Read the new bytes of a log at each call, with no colour codes."""

    def __init__(self, path):
        self.path = path
        self.offset = 0

    def read(self):
        try:
            with open(self.path, "rb") as log:
                log.seek(self.offset)
                data = log.read()
        except FileNotFoundError:
            return b""
        self.offset += len(data)
        return re.sub(rb"\x1b\[[0-9;]*m", b"", data)


class Steps:
    """Time each step and give it the stalls that the logs show during it."""

    def __init__(self):
        self.tails = (LogTail(EVOLUTION_LOG), LogTail(SERVICE_LOG))
        self.results = []

    def run(self, name, action):
        for tail in self.tails:
            tail.read()
        start = time.monotonic()
        detail = action()
        seconds = time.monotonic() - start
        # The watchdog reports a stall when the main loop runs again.
        time.sleep(1)
        found = [stall for tail in self.tails for stall in stalls(tail.read())]
        long_stalls = sorted((stall for stall in found if stall.ms > STALL_FAIL_MS),
                             key=lambda stall: stall.ms, reverse=True)
        result = {
            "step": name,
            "seconds": round(seconds, 2),
            "detail": detail,
            "stalls": len(found),
            "max_ms": max((stall.ms for stall in found), default=0),
            "over_limit": [{"ms": stall.ms, "kind": stall.kind, "frames": stall.frames}
                           for stall in long_stalls[:10]],
        }
        self.results.append(result)
        say(f"step {name}: {result['seconds']} s, {len(found)} stalls, longest {result['max_ms']} ms, "
            f"over {STALL_FAIL_MS} ms: {[(stall.ms, stall.kind) for stall in long_stalls]}")
        screenshot(f"after-{name}")


def setup():
    if not LIVE_USER:
        raise ScenarioFailure("no GUI_SCENARIO_USER: this scenario needs run.sh --live")
    write_standalone_mail_account(ACCOUNT, key=KEY, user=LIVE_USER)
    say(f"setup: account sources written for {LIVE_USER}")


def server_shape():
    """Return (the mailbox names, the name of the Inbox, the mail count of the Inbox)."""
    jmap = Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)
    ids = []
    while True:
        page = jmap.call("Mailbox/query", {"position": len(ids), "limit": PAGE})["ids"]
        ids.extend(page)
        if len(page) < PAGE:
            break
    boxes = []
    for start in range(0, len(ids), PAGE):
        boxes.extend(jmap.call("Mailbox/get", {
            "ids": ids[start:start + PAGE], "properties": ["name", "role", "totalEmails", "parentId"],
        })["list"])
    inbox = next(box for box in boxes if box.get("role") == "inbox")
    return boxes, inbox["name"], inbox["totalEmails"]


def rows():
    return message_list().queryTable().nRows


def press(key, times=1, pause=0.3):
    for _ in range(times):
        pyatspi.Registry.generateKeyboardEvent(KEYSYMS[key], None, pyatspi.KEY_SYM)
        time.sleep(pause)


def search_entry():
    """Return the text entry of the search bar: it has no name, and it comes after the label "Search:"."""
    def probe():
        for label in descendants(evolution(), "label", max_depth=40):
            if label.name != "Search:":
                continue
            parent = label.parent
            index = label.getIndexInParent()
            if parent is not None and index + 1 < parent.childCount:
                entry = parent.getChildAtIndex(index + 1)
                if entry is not None and entry.getRoleName() == "text":
                    return entry
        return None
    return wait_for(probe, "the search entry of the mail view")


def run():
    boxes, inbox, total = server_shape()
    top = [box["name"] for box in boxes if not box.get("parentId") and box.get("role") != "inbox"]
    say(f"server: {len(boxes)} mailboxes ({len(top)} top-level besides the Inbox), Inbox {inbox!r} with {total} mails")
    rng = random.Random(SEED)
    others = rng.sample(top, min(SWITCHES, len(top)))
    steps = Steps()

    authenticate(LIVE_PASSWORD, remember=True)

    def folder_tree_step():
        # The tree shows top-level folders until a parent is expanded.
        count = wait_for(lambda: (lambda n: n if n >= len(top) + 1 else None)(len(folder_cells(ACCOUNT))),
                         f"{len(top) + 1} top-level folders of {ACCOUNT!r}", timeout=SYNC_TIMEOUT)
        return {"cells": count}

    def first_open_step():
        select_folder(ACCOUNT, inbox)
        wait_for(lambda: rows() >= total or None, f"{total} rows in the message list", timeout=SYNC_TIMEOUT)
        return {"rows": rows()}

    def scroll_step():
        message_list().queryComponent().grabFocus()
        press("End", pause=1.0)
        press("Home", pause=1.0)
        press("Page_Down", times=20)
        press("End", pause=1.0)
        return {"rows": rows()}

    def switch_step():
        opened = []
        for name in others:
            start = time.monotonic()
            select_folder(ACCOUNT, name)
            opened.append({"folder": name, "seconds": round(time.monotonic() - start, 2), "rows": rows()})
        start = time.monotonic()
        select_folder(ACCOUNT, inbox)
        wait_for(lambda: rows() >= total or None, f"{total} rows in the Inbox again", timeout=SYNC_TIMEOUT)
        opened.append({"folder": inbox, "seconds": round(time.monotonic() - start, 2), "rows": rows()})
        return {"folders": opened}

    def search_step():
        entry = search_entry()
        set_text(entry, SEARCH)
        entry.queryComponent().grabFocus()
        start = time.monotonic()
        press("Return", pause=0.5)
        wait_for(lambda: rows() < total or None, "a search result with fewer rows than the Inbox",
                 timeout=SYNC_TIMEOUT)
        found = rows()
        searched = round(time.monotonic() - start, 2)
        start = time.monotonic()
        menu_item("Search/Clear")
        wait_for(lambda: rows() >= total or None, "the whole Inbox after the search", timeout=SYNC_TIMEOUT)
        return {"text": SEARCH, "rows": found, "search_s": searched,
                "clear_s": round(time.monotonic() - start, 2)}

    steps.run("folder-tree", folder_tree_step)
    steps.run("first-open", first_open_step)
    steps.run("scroll", scroll_step)
    steps.run("switch", switch_step)
    steps.run("search", search_step)
    steps.run("quit", lambda: (menu_item("File/Quit"), time.sleep(10), {})[2])

    ours = [stall["ms"] for result in steps.results for stall in result["over_limit"] if stall["kind"] == "ours"]
    summary = {"user": LIVE_USER, "mailboxes": len(boxes), "inbox_mails": total,
               "stall_fail_ms": STALL_FAIL_MS, "steps": steps.results}
    with open(SUMMARY, "w", encoding="utf-8") as out:
        json.dump(summary, out, indent=2)
    say(f"summary in {SUMMARY}")
    if ours:
        raise ScenarioFailure(f"{len(ours)} stalls over {STALL_FAIL_MS} ms in jmap code: {ours}")


main(setup, run)
