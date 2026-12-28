# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: a long soak of real Evolution against a real JMAP server.

Run it through ci/soak.sh, which runs this scenario with run.sh --live.
A load generator (GUI_SCENARIO_SOAK_LOAD, a soak-load.py) changes the
account on the server: new mail, moves, flag changes, deletes and mailbox
changes. At the same time, this script reads mail in Evolution: it selects
the folders of the special roles in turn and moves the cursor in the
message list. Evolution runs with the main-loop stall watchdog
(EVOLUTION_JMAP_STALL_MS).

At each interval, the script records the RSS and the open file descriptors
of each Evolution process of the session, the stalls that the log shows,
and the free disk space of XDG_CACHE_HOME (a shared runner can fill the
disk with another lane's build; GUI_SCENARIO_SOAK_DISK_FREE_MIN_KIB marks
that as a likely cause, separate from a product defect, when the run ends
with the floor already reached). It writes the samples to soak-samples.csv.
The account also has a collection with the address books and calendars of
the server. At the start, the reader opens the Contacts view with the
address book of the server and the Calendar view, so that both backends
stay open for the run. At the end, it stops the load, subscribes some
folders without a role (OTHER_FOLDERS) on the server and opens them, then
opens the Contacts view and the Calendar view,
and lets Evolution sync. The cache of each address book and calendar must
then have the ids of the server (soak_end_check.py). Evolution quits through
File/Quit. Then the cached rows of each folder that it read must match the
server: the same ids, the same seen and flagged flags, and the same counts.
The verdict is in soak-summary.json.

The relay of run.sh --live counts the requests per transport in
transport.json. The summary copies these counts: the API requests over
WebSocket and over HTTP, the WebSocket upgrades, reconnects and ended
connections. The requests of the load generator and of the checks of this
scenario are under "test_tools", not in these counts. It also counts the log
lines of a client that gives up WebSocket for the rest of its session. The
counts do not fail the scenario.

The scenario fails when Evolution ends before the quit, when a stall in
jmap code is longer than GUI_SCENARIO_SOAK_STALL_FAIL_MS, when a cached
folder does not match the server, or when 10 reader actions in a row fail.
One failed reader action, for example an AT-SPI timeout while Evolution is
busy, is a reader error in the summary and does not fail the scenario. A long stall in other code (GTK, an image
loader) does not fail the scenario; the summary lists the longest stalls
with their stacks. A stall in which the loop thread waited for a major page
fault has the kind "paging" and does not fail the scenario. A stall with no stack in which the
thread was in state D (an uninterruptible wait) has the kind "uninterruptible" and does not fail the scenario. A growth of RSS or of the descriptor count does not
fail the scenario. The summary gives the first, last and largest values.

Faults: GUI_SCENARIO_SOAK_FAULTS lists faults to inject, for example
"drop@20m:90s,stop@60m:150s". Each is KIND@START:LENGTH, with the start after
the load begins. "drop" makes the relay discard all the traffic of Evolution,
with no close frame, and reset the connections at the end. "stop" sends
SIGSTOP and later SIGCONT to the processes of the session that hold a
connection to the server. The reader waits while a fault is active. The
times of each fault are in soak-faults.jsonl and in the summary. A stall
in the time of a stop has the kind "stopped" and does not fail the run.

Settings, from the environment:
  GUI_SCENARIO_SOAK_DURATION       seconds of load (default 86400)
  GUI_SCENARIO_SOAK_INTERVAL       seconds between samples (default 600)
  GUI_SCENARIO_SOAK_RATE           server changes per second (default 1.0)
  GUI_SCENARIO_SOAK_STALL_FAIL_MS  a longer stall fails the run (default 1000)
  GUI_SCENARIO_SOAK_FAULTS         the faults to inject (default: none)
  GUI_SCENARIO_SOAK_DISK_FREE_MIN_KIB  a floor for the host free disk space, in KiB
                                   (default 524288, 512 MiB); at or below it when
                                   the run ends, the summary notes that a host
                                   disk condition, not a product defect, may be
                                   the cause
  GUI_SCENARIO_SEED                seed of the load and of the reader
"""

import csv
import glob
import json
import os
import random
import re
import signal
import sqlite3
import subprocess
import threading
import time
import urllib.parse

import pyatspi
from gi.repository import GLib

from scenario import (
    ARTIFACTS,
    JMAP_URL,
    LIVE_PASSWORD,
    LIVE_USER,
    Jmap,
    ScenarioFailure,
    SOURCES,
    authenticate,
    authentication_request,
    main,
    menu_item,
    message_list,
    message_table,
    say,
    screenshot,
    select_folder,
    select_source,
    wait_for,
    write_collection_account,
    write_standalone_mail_account,
)
from soak_disk import disk_free_kib, low_disk_hint
from soak_end_check import child_sources, object_check, other_folders
from soak_reader import Reader
from soak_stalls import planned, stalls, stop_windows

ACCOUNT = "JMAP soak"
COLLECTION = "JMAP soak collection"
KEY = "soak"
SOURCE_UID = f"{KEY}-mail"
DURATION = float(os.environ.get("GUI_SCENARIO_SOAK_DURATION") or "86400")
INTERVAL = float(os.environ.get("GUI_SCENARIO_SOAK_INTERVAL") or "600")
RATE = float(os.environ.get("GUI_SCENARIO_SOAK_RATE") or "1.0")
STALL_FAIL_MS = int(os.environ.get("GUI_SCENARIO_SOAK_STALL_FAIL_MS") or "1000")
DISK_FREE_MIN_KIB = int(os.environ.get("GUI_SCENARIO_SOAK_DISK_FREE_MIN_KIB") or str(512 * 1024))
LOAD = os.environ.get("GUI_SCENARIO_SOAK_LOAD", "")
FAULTS = os.environ.get("GUI_SCENARIO_SOAK_FAULTS") or ""
SEED = int(os.environ.get("GUI_SCENARIO_SEED") or random.SystemRandom().randrange(1 << 32))
# The roles of the folders that the reader opens and that the end check compares.
ROLES = ("inbox", "drafts", "sent", "trash", "junk")
# The seconds between two reader actions.
READ_PAUSE = 20.0
# The number of folders without a role that the end check opens and compares.
OTHER_FOLDERS = 3
# The seconds that the end check waits for the caches of contacts and events.
OBJECT_WAIT = 300
PAGE = 256
EVOLUTION_LOG = os.path.join(ARTIFACTS, "evolution.log")
SERVICE_LOG = os.path.join(ARTIFACTS, "dbus.log")
SAMPLES = os.path.join(ARTIFACTS, "soak-samples.csv")
SUMMARY = os.path.join(ARTIFACTS, "soak-summary.json")
LOAD_LOG = os.path.join(ARTIFACTS, "soak-load.jsonl")
TRANSPORT = os.path.join(ARTIFACTS, "transport.json")
FAULT_LOG = os.path.join(ARTIFACTS, "soak-faults.jsonl")
DROP_FILE = os.path.join(ARTIFACTS, "relay-drop")
FALLBACK = re.compile(rb"WebSocket upgrade failed; falling back to HTTP")
CALL = re.compile(rb"sending JMAP method call")
KEYSYMS = {"Home": 0xFF50, "Up": 0xFF52, "Down": 0xFF54, "End": 0xFF57}
PROCESSES = ("evolution", "evolution-source-registry", "evolution-addressbook-factory",
             "evolution-calendar-factory")
# Camel's message flags (camel-enums.h).
CAMEL_MESSAGE_FLAGGED = 1 << 3
CAMEL_MESSAGE_SEEN = 1 << 4


def seconds(text):
    """Return the seconds of a number with the optional suffix s, m or h."""
    units = {"s": 1, "m": 60, "h": 3600}
    return int(text.rstrip("smh")) * units.get(text[-1], 1)


def parse_faults(text):
    """Return a sorted list of (kind, start s, length s) for "drop@20m:90s,stop@1h:150s"."""
    faults = []
    for item in (part.strip() for part in text.split(",")):
        if not item:
            continue
        found = re.fullmatch(r"(drop|stop)@(\d+[smh]?):(\d+[smh]?)", item)
        if not found:
            raise ScenarioFailure(f"bad fault {item!r}; use KIND@START:LENGTH, KIND is drop or stop")
        faults.append((found.group(1), seconds(found.group(2)), seconds(found.group(3))))
    return sorted(faults, key=lambda fault: fault[1])


def server_pids():
    """Return the pids of the session that hold a TCP connection to the server."""
    port = urllib.parse.urlsplit(JMAP_URL).port
    inodes = set()
    for table in ("/proc/net/tcp", "/proc/net/tcp6"):
        try:
            with open(table, encoding="utf-8") as rows:
                lines = rows.read().splitlines()[1:]
        except OSError:
            continue
        for line in lines:
            fields = line.split()
            # The state 01 is ESTABLISHED. The client side has the server port as its remote port.
            if fields[3] == "01" and int(fields[2].rsplit(":", 1)[1], 16) == port:
                inodes.add(f"socket:[{fields[9]}]")
    found = []
    for pid in session_pids():
        try:
            links = {os.readlink(f"/proc/{pid}/fd/{fd}") for fd in os.listdir(f"/proc/{pid}/fd")}
        except OSError:
            continue
        if links & inodes:
            found.append(pid)
    return found


class Faults:
    """Run the faults at their times, in a thread, and log each begin and end."""

    def __init__(self, faults):
        self.faults = faults
        self.active = threading.Event()
        self.done = threading.Event()
        self.records = []
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self):
        self.started = time.monotonic()
        if self.faults:
            self.thread.start()

    def stop(self):
        self.done.set()
        if self.faults:
            self.thread.join(timeout=300)

    def record(self, **fields):
        fields["time"] = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime()) + "Z"
        fields["elapsed_s"] = round(time.monotonic() - self.started)
        self.records.append(fields)
        with open(FAULT_LOG, "a", encoding="utf-8") as log:
            log.write(json.dumps(fields) + "\n")
        say(f"fault: {fields}")

    def _run(self):
        for kind, start, length in self.faults:
            if self.done.wait(max(0, start - (time.monotonic() - self.started))):
                return
            self.active.set()
            try:
                (self._drop if kind == "drop" else self._stop)(length)
            finally:
                self.active.clear()

    def _drop(self, length):
        open(DROP_FILE, "w", encoding="utf-8").close()
        self.record(kind="drop", event="begin", length_s=length)
        try:
            self.done.wait(length)
        finally:
            os.remove(DROP_FILE)
            self.record(kind="drop", event="end")

    def _stop(self, length):
        pids = server_pids()
        names = {pid: name for pid, name in session_pids().items() if pid in pids}
        for pid in pids:
            os.kill(pid, signal.SIGSTOP)
        self.record(kind="stop", event="begin", length_s=length, processes=names)
        try:
            self.done.wait(length)
        finally:
            for pid in pids:
                try:
                    os.kill(pid, signal.SIGCONT)
                except ProcessLookupError:
                    pass
            self.record(kind="stop", event="end", processes=names)


def setup():
    if not LIVE_USER:
        raise ScenarioFailure("no GUI_SCENARIO_USER: run this scenario through ci/soak.sh")
    if not os.path.isfile(LOAD):
        raise ScenarioFailure(f"no load generator at GUI_SCENARIO_SOAK_LOAD={LOAD!r}")
    write_standalone_mail_account(ACCOUNT, key=KEY, user=LIVE_USER)
    write_collection_account(COLLECTION, user=LIVE_USER)
    say(f"setup: account sources written for {LIVE_USER}")


def server():
    return Jmap(user=LIVE_USER, password=LIVE_PASSWORD, rebase=True)


def session_pids():
    """Return {pid: name} of the processes of this session that PROCESSES names."""
    marker = f"XDG_CACHE_HOME={os.environ['XDG_CACHE_HOME']}".encode()
    pids = {}
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            with open(f"/proc/{entry}/comm", encoding="utf-8") as comm:
                name = comm.read().strip()
            if not any(process.startswith(name) for process in PROCESSES):
                continue
            with open(f"/proc/{entry}/environ", "rb") as environ:
                if marker in environ.read().split(b"\0"):
                    pids[int(entry)] = name
        except OSError:
            pass
    return pids


def evolution_pid():
    pids = [pid for pid, name in session_pids().items() if name == "evolution"]
    return pids[0] if pids else None


def usage(pid):
    """Return (RSS in KiB, open descriptors) of `pid`, or None when it ended."""
    try:
        with open(f"/proc/{pid}/status", encoding="utf-8") as status:
            rss = next(int(line.split()[1]) for line in status if line.startswith("VmRSS:"))
        return rss, len(os.listdir(f"/proc/{pid}/fd"))
    except (OSError, StopIteration):
        return None


class LogTail:
    """Read the new bytes of a log at each call."""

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


def mailbox_names(jmap):
    """Return {role: name} of the role mailboxes on the server."""
    found = jmap.call("Mailbox/get", {"properties": ["name", "role"]})["list"]
    return {box["role"]: box["name"] for box in found if box.get("role") in ROLES}


def server_rows(jmap, mailbox):
    """Return {id: (seen, flagged)} of the mailbox with the id `mailbox`."""
    ids = []
    while True:
        page = jmap.call(
            "Email/query", {"filter": {"inMailbox": mailbox}, "position": len(ids), "limit": PAGE}
        )["ids"]
        ids.extend(page)
        if len(page) < PAGE:
            break
    rows = {}
    for start in range(0, len(ids), PAGE):
        found = jmap.call(
            "Email/get", {"ids": ids[start : start + PAGE], "properties": ["keywords"]}
        )["list"]
        for email in found:
            keywords = email.get("keywords") or {}
            rows[email["id"]] = ("$seen" in keywords, "$flagged" in keywords)
    return rows


def cache_database():
    candidates = [
        os.path.join(os.environ[base], "evolution", "mail", SOURCE_UID, "folders.db")
        for base in ("XDG_CACHE_HOME", "XDG_DATA_HOME")
    ]
    path = next((path for path in candidates if os.path.exists(path)), None)
    if path is None:
        raise ScenarioFailure(f"no folders.db in {candidates}")
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def cache_rows(database, folder):
    """Return ({uid: (seen, flagged)}, saved_count, unread_count) of `folder`, or None."""
    found = database.execute(
        "SELECT saved_count, unread_count FROM folders WHERE folder_name = ?", (folder,)
    ).fetchone()
    if found is None:
        return None
    table = message_table(database, folder)
    rows = {
        uid: (flags & CAMEL_MESSAGE_SEEN != 0, flags & CAMEL_MESSAGE_FLAGGED != 0)
        for uid, flags in database.execute(f"SELECT uid, flags FROM {table}")
    }
    return rows, found[0], found[1]


def compare(role, expected, cached):
    """Return the differences of one folder as text, or an empty list."""
    if cached is None:
        return [f"{role}: the folder is not in the cache"]
    rows, saved, unread = cached
    problems = []
    missing = sorted(set(expected) - set(rows))
    extra = sorted(set(rows) - set(expected))
    if missing or extra:
        problems.append(f"{role}: missing {missing[:20]}, extra {extra[:20]}")
    wrong = {uid: (flags, rows[uid]) for uid, flags in expected.items() if uid in rows and rows[uid] != flags}
    if wrong:
        problems.append(f"{role}: flags differ (server, cache): {dict(list(wrong.items())[:20])}")
    unseen = sum(1 for seen, _ in expected.values() if not seen)
    if (saved, unread) != (len(expected), unseen):
        problems.append(f"{role}: counts (saved, unread) {(saved, unread)} != {(len(expected), unseen)}")
    return problems


def open_folder(name, tries=3):
    """Select a folder; try again when a change of the folder tree loses the selection."""
    for attempt in range(tries):
        try:
            select_folder(ACCOUNT, name)
            return
        except ScenarioFailure:
            if attempt == tries - 1:
                raise
            say(f"the folder tree lost {name!r}; select it again")


def authenticate_all(titles, timeout=300):
    """Answer the password dialogs `titles` in the order in which Evolution shows them."""
    pending = list(titles)
    deadline = time.monotonic() + timeout
    while pending:
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"no password dialog {pending} after {timeout} s")
        for title in [title for title in pending if authentication_request(title) is not None]:
            authenticate(LIVE_PASSWORD, remember=True, title=title)
            pending.remove(title)
        time.sleep(1)


def open_objects(books):
    """Open the Contacts view with each address book in `books`, then the Calendar and Mail views.

    The Calendar view opens each selected calendar, and a new calendar is selected.
    """
    menu_item("View/Window/Contacts")
    for book in books:
        select_source(book)
    menu_item("View/Window/Calendar")
    time.sleep(5)
    menu_item("View/Window/Mail")


def child_source_paths():
    """Return the source files; EDS keeps the children of a collection in a subdirectory of the cache."""
    cache = os.path.join(os.environ["XDG_CACHE_HOME"], "evolution", "sources")
    return (glob.glob(os.path.join(SOURCES, "*.source"))
            + glob.glob(os.path.join(cache, "**", "*.source"), recursive=True))


def check_objects(jmap):
    """Compare the contacts and events of the server with the caches; wait up to OBJECT_WAIT s.

    The load uses one account on Stalwart for mail, contacts and calendars,
    so the calls go to the mail account. Return (problems, counts).
    """
    cache = os.path.join(os.environ["XDG_CACHE_HOME"], "evolution")
    deadline = time.monotonic() + OBJECT_WAIT
    while True:
        sources = child_sources(child_source_paths())
        problems, counts = [], {}
        for kind, directory in (("contacts", "addressbook"), ("events", "calendar")):
            found, counts[kind] = object_check(jmap.call, kind, sources, os.path.join(cache, directory))
            problems.extend(found)
        if not problems or time.monotonic() > deadline:
            return problems, counts
        time.sleep(10)


def read_once(rng, folders):
    """Read mail as a user does: open a folder, move the cursor in the list."""
    open_folder(rng.choice(folders))
    table = message_list()
    table.queryComponent().grabFocus()
    for _ in range(rng.randint(1, 5)):
        key = rng.choice(("Down", "Up", "Home", "End"))
        pyatspi.Registry.generateKeyboardEvent(KEYSYMS[key], None, pyatspi.KEY_SYM)
        time.sleep(0.3)


def reader_error(count, text):
    """Record a failed reader action; the first three get a screenshot."""
    if count <= 3:
        screenshot(f"reader-error-{count}")
    say(f"reader: {text}")


def wait_quiet(tail, quiet=10.0, timeout=300):
    """Wait until the log shows no JMAP call for `quiet` s."""
    last = time.monotonic()
    deadline = last + timeout
    data = b""
    while time.monotonic() - last < quiet:
        if time.monotonic() > deadline:
            raise ScenarioFailure(f"Evolution still makes JMAP calls after {timeout} s")
        time.sleep(1)
        new = tail.read()
        data += new
        if CALL.search(new):
            last = time.monotonic()
    return data


def start_load():
    environment = dict(os.environ, STALWART_URL=JMAP_URL, STALWART_USER=LIVE_USER,
                       STALWART_PASSWORD=LIVE_PASSWORD)
    with open(os.path.join(ARTIFACTS, "soak-load.txt"), "w", encoding="utf-8") as out:
        return subprocess.Popen(
            ["python3", LOAD, "--duration", str(DURATION), "--rate", str(RATE),
             "--seed", str(SEED), "--log", LOAD_LOG],
            env=environment, stdout=out, stderr=subprocess.STDOUT,
        )


def load_summary():
    try:
        with open(LOAD_LOG, encoding="utf-8") as log:
            lines = log.readlines()
    except FileNotFoundError:
        return {}
    summary = json.loads(lines[-1]) if lines else {}
    return summary if summary.get("type") == "summary" else {}


def transport_summary(fallbacks):
    """Return the counts of the relay, and the fallback lines of the log."""
    # The relay writes its counts every 5 s. Wait for a write after this call.
    called = time.time()
    for _ in range(30):
        if os.path.exists(TRANSPORT) and os.path.getmtime(TRANSPORT) > called:
            break
        time.sleep(1)
    try:
        with open(TRANSPORT, encoding="utf-8") as counts:
            relay = json.load(counts)
    except (OSError, ValueError) as error:
        relay = {"error": f"no counts of the relay: {error}"}
    return {
        "requests": {"websocket": relay.get("websocket_requests"), "http": relay.get("http_api_requests"),
                     "test_tools": relay.get("test_tools")},
        "websocket_upgrades": relay.get("websocket_upgrades"),
        "websocket_reconnects": relay.get("websocket_reconnects"),
        "websocket_connections_ended": relay.get("websocket_connections_ended"),
        "fallback_log_lines": fallbacks,
        "relay": relay,
    }


def run():
    say(f"seed {SEED}, {DURATION:.0f} s of load at {RATE} changes/s, a sample each {INTERVAL:.0f} s")
    rng = random.Random(SEED)
    jmap = server()
    names = mailbox_names(jmap)
    say(f"folders to read: {names}")
    evolution_tail, service_tail = LogTail(EVOLUTION_LOG), LogTail(SERVICE_LOG)

    authenticate_all(("Mail authentication request", "Authentication request"))
    open_folder(names["inbox"])
    wait_quiet(evolution_tail)
    books = [book["name"] for book in jmap.call("AddressBook/get", {"properties": ["name"]})["list"]]
    open_objects(books)
    open_folder(names["inbox"])
    watched = evolution_pid()
    if watched is None:
        raise ScenarioFailure("no Evolution process of this session")
    faults = Faults(parse_faults(FAULTS))
    folders = [names[role] for role in ROLES if role in names]
    # An AT-SPI call to a busy Evolution can fail with a GLib.GError timeout.
    reader = Reader(lambda: read_once(rng, folders), (ScenarioFailure, GLib.GError), reader_error, ScenarioFailure)

    columns = ["elapsed_s", "pid", "process", "rss_kib", "fds", "stalls", "max_stall_ms",
               "reader_actions", "disk_free_kib"]
    all_stalls = []
    fallbacks = 0
    problems = []
    first, last, peak = {}, {}, {}
    disk_samples = []
    with open(SAMPLES, "w", newline="", encoding="utf-8") as out:
        samples = csv.writer(out)
        samples.writerow(columns)
        load = start_load()
        start = time.monotonic()
        faults.start()
        next_sample = start
        try:
            while True:
                now = time.monotonic()
                if now >= next_sample:
                    logs = (evolution_tail.read(), service_tail.read())
                    found = stalls(logs[0]) + stalls(logs[1])
                    fallbacks += sum(len(FALLBACK.findall(log)) for log in logs)
                    all_stalls.extend(found)
                    free_kib = disk_free_kib(os.environ["XDG_CACHE_HOME"])
                    disk_samples.append(free_kib)
                    for pid, name in sorted(session_pids().items()):
                        measured = usage(pid)
                        if measured is None:
                            continue
                        key = f"{name}[{pid}]"
                        first.setdefault(key, measured)
                        last[key] = measured
                        peak[key] = tuple(max(a, b) for a, b in zip(peak.get(key, measured), measured))
                        samples.writerow([round(now - start), pid, name, *measured, len(found),
                                          max((stall.ms for stall in found), default=0), reader.actions,
                                          free_kib])
                    out.flush()
                    say(f"sample at {now - start:.0f} s: {dict(last)}, stalls "
                        f"{[(stall.ms, stall.kind) for stall in found]}, disk free {free_kib} KiB")
                    next_sample += INTERVAL
                if usage(watched) is None:
                    problems.append(f"Evolution (pid {watched}) ended at {now - start:.0f} s")
                    hint = low_disk_hint(disk_samples, DISK_FREE_MIN_KIB)
                    if hint:
                        problems.append(hint)
                    break
                if load.poll() is not None:
                    break
                if faults.active.is_set():
                    time.sleep(1)
                    continue
                reader.step()
                time.sleep(rng.uniform(0, READ_PAUSE))
        finally:
            faults.stop()
            if load.poll() is None:
                load.send_signal(signal.SIGTERM)
            load.wait(timeout=120)

    summary = {
        "seed": SEED,
        "duration_s": DURATION,
        "rate": RATE,
        "interval_s": INTERVAL,
        "reader_actions": reader.actions,
        "reader_errors": len(reader.errors),
        "faults": faults.records,
        "load": {key: load_summary().get(key) for key in ("total_changes", "stats")},
        "processes": {key: {"first": first[key], "last": last[key], "peak": peak[key]} for key in first},
        "disk_free_kib": {
            "first": disk_samples[0] if disk_samples else None,
            "last": disk_samples[-1] if disk_samples else None,
            "min": min(disk_samples) if disk_samples else None,
        },
    }
    if not problems:
        say("load ended: the reader opens each folder once more, then File/Quit")
        others = other_folders(rng, jmap.call("Mailbox/get", {"properties": ["name", "role", "parentId"]})["list"],
                               OTHER_FOLDERS)
        compared = [(role, jmap.mailbox_id(role), names[role]) for role in ROLES if role in names]
        compared += [(f"other {name!r}", mailbox, name) for mailbox, name in others]
        # The load makes mailboxes that are not subscribed, and Evolution does not show them.
        for mailbox, _ in others:
            jmap.call("Mailbox/set", {"update": {mailbox: {"isSubscribed": True}}})
        for _, _, name in compared:
            open_folder(name)
            wait_quiet(evolution_tail)
        books = [book["name"] for book in jmap.call("AddressBook/get", {"properties": ["name"]})["list"]]
        open_objects(books)
        found, counts = check_objects(jmap)
        problems.extend(found)
        summary["end_check"] = {"folders": [label for label, _, _ in compared], **counts}
        say(f"cache: contacts and events {counts}, {'OK' if not found else 'MISMATCH'}")
        screenshot("before-quit")
        menu_item("File/Quit")
        wait_for(lambda: evolution_pid() is None, "Evolution quits", timeout=300)
        logs = (evolution_tail.read(), service_tail.read())
        all_stalls.extend(stalls(logs[0]) + stalls(logs[1]))
        fallbacks += sum(len(FALLBACK.findall(log)) for log in logs)

        database = cache_database()
        try:
            folders = [row[0] for row in database.execute("SELECT folder_name FROM folders")]
            say(f"cache: folders {folders}")
            for label, mailbox, name in compared:
                expected = server_rows(jmap, mailbox)
                found = compare(label, expected, cache_rows(database, name))
                problems.extend(found)
                say(f"cache: {label} has {len(expected)} rows on the server, {'OK' if not found else 'MISMATCH'}")
        finally:
            database.close()

    # A stop fault stops the watchdog too, and it reports the stop as a stall.
    all_stalls = planned(all_stalls, stop_windows(faults.records), STALL_FAIL_MS)
    long_stalls = sorted(
        (stall for stall in all_stalls if stall.ms > STALL_FAIL_MS), key=lambda stall: stall.ms, reverse=True)
    ours = [stall.ms for stall in long_stalls if stall.kind == "ours"]
    if ours:
        problems.append(f"{len(ours)} stalls over {STALL_FAIL_MS} ms in jmap code: {ours[:10]}")
    summary["stalls"] = {
        "count": len(all_stalls),
        "max_ms": max((stall.ms for stall in all_stalls), default=0),
        "over_limit": {kind: sum(1 for stall in long_stalls if stall.kind == kind)
                       for kind in ("ours", "other", "unknown", "uninterruptible", "stopped", "paging")},
        "longest": [{"ms": stall.ms, "kind": stall.kind, "faults": stall.faults, "state": stall.state,
                     "wchan": stall.wchan, "frames": stall.frames}
                    for stall in long_stalls[:10]],
    }
    summary["transport"] = transport_summary(fallbacks)
    summary["problems"] = problems
    with open(SUMMARY, "w", encoding="utf-8") as out:
        json.dump(summary, out, indent=2)
    say(f"summary: {json.dumps(summary)}")
    if problems:
        raise ScenarioFailure("; ".join(problems))


main(setup, run)
