# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: SIGKILL of Evolution during a mail sync does not corrupt the cache.

`jmap-mail --test sigkill_replay` kills a Camel child process. This scenario
kills the real Evolution, with its own summary saves and timers. Each round
changes the server (new mail, `$seen` and `$flagged` toggles, deletes, moves
to Archive), starts Evolution and sends SIGKILL after a random number of
JMAP calls. Small mock pages make one sync many calls. Each fourth round
opens the Inbox, waits for the sync, changes the server again so that a
push starts a refresh, and kills Evolution after that refresh. The next
start must then ask for a delta, not list the Inbox in full.

After the kills, one clean start syncs and quits through File/Quit. Then the
rows of the Inbox in the Camel cache (`folders.db`) must match the server:
the same ids, the same seen and flagged flags, and the same saved and unread
counts.

GUI_SCENARIO_KILLS sets the number of kills (default 10). The audit run uses
50. GUI_SCENARIO_SEED repeats a run; the transcript prints the seed.
"""

import json
import os
import random
import re
import signal
import sqlite3
import subprocess
import time

from scenario import (
    ARTIFACTS,
    EVOLUTION_PROCESS,
    Jmap,
    ScenarioFailure,
    dismiss_first_run_dialogs,
    evolution,
    expect_no_errors,
    main,
    menu_item,
    message_table,
    say,
    select_folder,
    wait_for,
    write_standalone_mail_account,
)

ACCOUNT = "JMAP scenario mail"
SOURCE_UID = "scenario-mail"
MESSAGES = 600
PAGE = 40
KILLS = int(os.environ.get("GUI_SCENARIO_KILLS") or "10")
SEED = int(os.environ.get("GUI_SCENARIO_SEED") or random.SystemRandom().randrange(1 << 32))
SEED_PATH = os.path.join(ARTIFACTS, "sigkill-mail-sync-seed.json")
EVOLUTION_LOG = os.path.join(ARTIFACTS, "evolution.log")
CALL = re.compile(rb"sending JMAP method call")
INBOX_LISTING = re.compile(rb'listing messages in mailbox mailbox_id="M1"')
# Camel's message flags (camel-enums.h).
CAMEL_MESSAGE_FLAGGED = 1 << 3
CAMEL_MESSAGE_SEEN = 1 << 4


def write_seed():
    """Write the `--seed` JSON: an Inbox with MESSAGES messages, some seen or flagged."""
    emails = []
    for n in range(MESSAGES):
        keywords = []
        if n % 3 == 0:
            keywords.append("$seen")
        if n % 7 == 0:
            keywords.append("$flagged")
        emails.append(
            {
                "mailboxId": "M1",
                "from": {"name": "Sender", "email": "sender@example.test"},
                "to": [{"name": "Alice", "email": "alice@example.com"}],
                "subject": f"Kill replay {n:04}",
                "textBody": f"Body of message {n}.",
                "receivedAt": f"2026-01-{1 + n // 24 % 28:02}T{n % 24:02}:00:00Z",
                "keywords": keywords,
            }
        )
    seed = {
        "accounts": [
            {
                "id": "A1",
                "name": "alice@example.com",
                "mailboxes": [
                    {"id": "M1", "name": "Inbox", "role": "inbox"},
                    {"id": "M2", "name": "Archive", "role": "archive"},
                    {"id": "M3", "name": "Drafts", "role": "drafts"},
                    {"id": "M4", "name": "Sent", "role": "sent"},
                    {"id": "M5", "name": "Trash", "role": "trash"},
                ],
                "emails": emails,
            }
        ]
    }
    os.makedirs(ARTIFACTS, exist_ok=True)
    with open(SEED_PATH, "w", encoding="utf-8") as out:
        json.dump(seed, out)
    return SEED_PATH


def setup():
    write_standalone_mail_account(ACCOUNT)
    say("setup: account source written")


def server_inbox(server, inbox):
    """Return {id: (seen, flagged)} of the Inbox, paged by the mock's limits."""
    ids = []
    while True:
        page = server.call(
            "Email/query", {"filter": {"inMailbox": inbox}, "position": len(ids), "limit": PAGE}
        )["ids"]
        ids.extend(page)
        if len(page) < PAGE:
            break
    rows = {}
    for start in range(0, len(ids), PAGE):
        found = server.call(
            "Email/get", {"ids": ids[start : start + PAGE], "properties": ["keywords"]}
        )["list"]
        for email in found:
            keywords = email.get("keywords") or {}
            rows[email["id"]] = ("$seen" in keywords, "$flagged" in keywords)
    return rows


def change_server(server, inbox, archive, rng, round_number):
    """Make random server changes in the Inbox, as another client would."""
    rows = server_inbox(server, inbox)
    ids = sorted(rows)
    create = {
        f"n{k}": {
            "mailboxIds": {inbox: True},
            "from": [{"name": "Sender", "email": "sender@example.test"}],
            "to": [{"name": "Alice", "email": "alice@example.com"}],
            "subject": f"Kill replay round {round_number} new {k}",
            "receivedAt": "2026-02-01T00:00:00Z",
            "keywords": {},
            "bodyValues": {"b": {"value": "New."}},
            "textBody": [{"partId": "b", "type": "text/plain"}],
        }
        for k in range(rng.randint(1, 4))
    }
    update = {}
    for email_id in rng.sample(ids, 6):
        seen, flagged = rows[email_id]
        update[email_id] = {"keywords/$seen": None if seen else True}
    for email_id in rng.sample(ids, 3):
        seen, flagged = rows[email_id]
        patch = update.setdefault(email_id, {})
        patch["keywords/$flagged"] = None if flagged else True
    untouched = [email_id for email_id in ids if email_id not in update]
    gone = rng.sample(untouched, 4)
    for email_id in gone[:2]:
        update[email_id] = {f"mailboxIds/{inbox}": None, f"mailboxIds/{archive}": True}
    response = server.call(
        "Email/set", {"create": create, "update": update, "destroy": gone[2:]}
    )
    if response.get("notCreated") or response.get("notUpdated") or response.get("notDestroyed"):
        raise ScenarioFailure(f"the server refused a change: {response}")


def evolution_pids():
    """Return the pids of the Evolution processes of this scenario's profile."""
    cache = os.environ["XDG_CACHE_HOME"]
    pids = []
    found = subprocess.run(["pgrep", "-x", EVOLUTION_PROCESS], capture_output=True, text=True)
    for pid in found.stdout.split():
        try:
            with open(f"/proc/{pid}/environ", "rb") as environ:
                if f"XDG_CACHE_HOME={cache}".encode() in environ.read().split(b"\0"):
                    pids.append(int(pid))
        except OSError:
            pass
    return pids


def alive(pid):
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8") as stat:
            return stat.read().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return False


def kill_evolution(children):
    pids = evolution_pids()
    if not pids:
        raise ScenarioFailure("no Evolution process to kill")
    for pid in pids:
        os.kill(pid, signal.SIGKILL)
    for child in children:
        child.poll()
    wait_for(lambda: not any(alive(pid) for pid in pids), "Evolution ends after SIGKILL")
    wait_for(lambda: evolution() is None, "Evolution leaves the AT-SPI tree")


def start_evolution(children):
    with open(EVOLUTION_LOG, "a", encoding="utf-8") as log:
        children.append(subprocess.Popen(["evolution", "-c", "mail", "--force-online"], stdout=log, stderr=log))
    wait_for(lambda: evolution() is not None, "Evolution starts")


def log_since(offset):
    """Return the Evolution log after byte `offset`, without colour codes."""
    with open(EVOLUTION_LOG, "rb") as log:
        log.seek(offset)
        return re.sub(rb"\x1b\[[0-9;]*m", b"", log.read())


def calls_since(offset):
    return len(CALL.findall(log_since(offset)))


def wait_for_call(offset, count, quiet=3.0, timeout=120):
    """Wait until the log shows `count` JMAP calls after `offset`.

    Stop earlier when no new call comes for `quiet` s after the first one.
    Answer the authentication request of a new profile while waiting.
    """
    seen, since, polled = 0, time.monotonic(), 0.0
    deadline = since + timeout
    while seen < count and not (seen and time.monotonic() - since >= quiet):
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"Evolution made {seen} JMAP calls in {timeout} s")
        if not seen and time.monotonic() - polled > 0.5:
            dismiss_first_run_dialogs()
            polled = time.monotonic()
        time.sleep(0.01)
        now = calls_since(offset)
        if now != seen:
            seen, since = now, time.monotonic()
    return seen


def wait_quiet(offset, quiet=3.0):
    """Wait until Evolution makes JMAP calls after `offset`, then none for `quiet` s."""
    return wait_for_call(offset, 1 << 30, quiet)


def cache_rows():
    """Return ({uid: (seen, flagged)}, saved_count, unread_count) of the cached Inbox."""
    candidates = [
        os.path.join(os.environ[base], "evolution", "mail", SOURCE_UID, "folders.db")
        for base in ("XDG_CACHE_HOME", "XDG_DATA_HOME")
    ]
    path = next((path for path in candidates if os.path.exists(path)), None)
    if path is None:
        raise ScenarioFailure(f"no folders.db in {candidates}")
    say(f"cache: {path}")
    database = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        names = [row[0] for row in database.execute("SELECT folder_name FROM folders")]
        say(f"cache: folders {names}")
        inbox = next((name for name in names if name.lower() in ("inbox", "m1")), None)
        if inbox is None:
            raise ScenarioFailure(f"no Inbox in the cache: {names}")
        saved, unread = database.execute(
            "SELECT saved_count, unread_count FROM folders WHERE folder_name = ?", (inbox,)
        ).fetchone()
        table = message_table(database, inbox)
        rows = {
            uid: (flags & CAMEL_MESSAGE_SEEN != 0, flags & CAMEL_MESSAGE_FLAGGED != 0)
            for uid, flags in database.execute(f"SELECT uid, flags FROM {table}")
        }
    finally:
        database.close()
    return rows, saved, unread


def run():
    say(f"seed {SEED}, {KILLS} kills")
    rng = random.Random(SEED)
    server = Jmap()
    inbox = server.mailbox_id("inbox")
    archive = server.mailbox_id("archive")
    children = []

    offset = 0
    after_sync = False
    # The calls of the last start that ran to the end. A first listing makes about 45.
    full_start = 45
    for round_number in range(KILLS + 1):
        if round_number:
            change_server(server, inbox, archive, rng, round_number)
            offset = os.path.getsize(EVOLUTION_LOG)
            start_evolution(children)
        if round_number == KILLS:
            select_folder(ACCOUNT, "Inbox")
            wait_quiet(offset)
        elif round_number % 4 == 3:
            select_folder(ACCOUNT, "Inbox")
            full_start = wait_quiet(offset)
            # New mail while Evolution runs: a push starts a refresh that
            # Evolution itself did not ask for.
            pushed = os.path.getsize(EVOLUTION_LOG)
            change_server(server, inbox, archive, rng, round_number)
            wait_quiet(pushed)
            time.sleep(rng.uniform(0, 3))
        else:
            wait_for_call(offset, rng.randint(1, full_start))
        if after_sync and INBOX_LISTING.search(log_since(offset)):
            raise ScenarioFailure(
                f"seed {SEED}: round {round_number}: the start after a kill of a synced "
                "Evolution lists the Inbox in full"
            )
        if round_number == KILLS:
            break
        calls = calls_since(offset)
        kill_evolution(children)
        after_sync = round_number % 4 == 3
        say(f"round {round_number}: SIGKILL after {calls} JMAP calls, {'after' if after_sync else 'during'} the sync")

    menu_item("File/Quit")
    wait_for(lambda: not evolution_pids(), "Evolution quits", timeout=120)
    say("evolution: synced once more, then File/Quit")

    expected = server_inbox(server, inbox)
    rows, saved, unread = cache_rows()
    missing = sorted(set(expected) - set(rows))
    extra = sorted(set(rows) - set(expected))
    if missing or extra:
        raise ScenarioFailure(f"seed {SEED}: rows differ from the server, missing {missing}, extra {extra}")
    wrong = {uid: (flags, rows[uid]) for uid, flags in expected.items() if rows[uid] != flags}
    if wrong:
        raise ScenarioFailure(f"seed {SEED}: flags differ (server, cache): {wrong}")
    unseen = sum(1 for seen, _ in expected.values() if not seen)
    if (saved, unread) != (len(expected), unseen):
        raise ScenarioFailure(
            f"seed {SEED}: counts (saved, unread) {(saved, unread)} != {(len(expected), unseen)}"
        )
    say(f"cache: {len(rows)} rows, flags and counts match the server")
    expect_no_errors()


main(
    setup,
    run,
    mock_args=(
        "--seed",
        write_seed(),
        "--query-page-size",
        str(PAGE),
        "--objects-in-get",
        str(PAGE),
        "--changes-page-size",
        "25",
    ),
)
