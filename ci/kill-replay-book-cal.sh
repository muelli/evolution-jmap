#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Kill-replay test for the JMAP address book and calendar EDS backends.
#
# Creates a dedicated throwaway account on a Stalwart server, pre-seeds
# contacts and recurring calendar events, runs a background load generator
# (soak-load.py) that continuously creates, edits, and deletes objects, and
# sends SIGKILL to evolution-addressbook-factory and evolution-calendar-factory
# at random points during sync (default: 50 times each).
#
# After each factory's kill rounds finish, the script checks SQLite cache
# integrity, runs one clean recovery sync on the surviving cache, and compares
# all UIDs and per-object canonical SHA-256 content hashes between the EDS
# cache and the authoritative JMAP server state. The throwaway account, its
# DKIM keys, and its domain are always removed on exit.
#
# Environment variables:
#   SOAK_LOAD_PY       Path to soak-load.py (default: ci/soak-load.py)
#   KILLS              SIGKILL rounds per factory (default: 50)
#   SEED               Deterministic PRNG seed (default: 20261201)
#   RATE               soak-load.py mutation rate in ops/s (default: 5.0)
#   PRE_SEED_CONTACTS  Initial contacts seeded before kills (default: 120)
#   PRE_SEED_EVENTS    Initial recurring events seeded before kills (default: 80)
#   STALWART_URL       Stalwart JMAP base URL (or ~/.config/evolution-jmap/stalwart-creds)
#   STALWART_USER      Stalwart admin username (default: admin)
#   STALWART_PASSWORD  Stalwart admin password
#   BOOK_MODULE        Path to libjmap_backend_book_module.so (auto-detected)
#   CAL_MODULE         Path to libjmap_backend_cal_module.so (auto-detected)
#   REPORT_JSON        Optional path to write a JSON summary report
#   KEEP_SCRATCH       Set to 1 to preserve temporary directories on exit

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SOAK_LOAD_PY="${SOAK_LOAD_PY:-$REPO_ROOT/ci/soak-load.py}"

if [ ! -f "$SOAK_LOAD_PY" ]; then
    echo "Error: soak-load.py not found at '$SOAK_LOAD_PY'." >&2
    echo "Set SOAK_LOAD_PY=/path/to/soak-load.py and retry." >&2
    exit 1
fi

find_module() {
    local libname="$1"
    local candidate
    for candidate in \
        "$REPO_ROOT/build/cargo-target/release/$libname" \
        "$REPO_ROOT/build/cargo-target/debug/$libname" \
        "$REPO_ROOT/rust/target/release/$libname" \
        "$REPO_ROOT/rust/target/debug/$libname"
    do
        if [ -f "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

if [ -z "${BOOK_MODULE:-}" ]; then
    BOOK_MODULE="$(find_module libjmap_backend_book_module.so || true)"
fi
if [ -z "${CAL_MODULE:-}" ]; then
    CAL_MODULE="$(find_module libjmap_backend_cal_module.so || true)"
fi

if [ -z "$BOOK_MODULE" ] || [ -z "$CAL_MODULE" ]; then
    echo "Building jmap-backend-book-module and jmap-backend-cal-module (release)..." >&2
    cargo build --manifest-path "$REPO_ROOT/rust/Cargo.toml" --release \
        -p jmap-backend-book-module -p jmap-backend-cal-module
    BOOK_MODULE="${BOOK_MODULE:-$REPO_ROOT/rust/target/release/libjmap_backend_book_module.so}"
    CAL_MODULE="${CAL_MODULE:-$REPO_ROOT/rust/target/release/libjmap_backend_cal_module.so}"
fi

if [ ! -f "$BOOK_MODULE" ] || [ ! -f "$CAL_MODULE" ]; then
    echo "Error: backend shared libraries not found: BOOK_MODULE='$BOOK_MODULE' CAL_MODULE='$CAL_MODULE'" >&2
    exit 1
fi

export REPO_ROOT SOAK_LOAD_PY BOOK_MODULE CAL_MODULE
export KILLS="${KILLS:-50}"
export SEED="${SEED:-20261201}"
export RATE="${RATE:-5.0}"
export PRE_SEED_CONTACTS="${PRE_SEED_CONTACTS:-120}"
export PRE_SEED_EVENTS="${PRE_SEED_EVENTS:-80}"
export KEEP_SCRATCH="${KEEP_SCRATCH:-0}"

exec python3 - <<'PYEOF'
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later

import base64
import datetime
import hashlib
import json
import os
import random
import re
import secrets
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request

CORE = "urn:ietf:params:jmap:core"
ADMIN = "urn:stalwart:jmap"
CONTACTS = "urn:ietf:params:jmap:contacts"
CALENDARS = "urn:ietf:params:jmap:calendars"

FIRST_NAMES = [
    "Alice", "Bob", "Carol", "Dave", "Eve", "Frank", "Grace", "Heidi",
    "Ivan", "Judy", "Mallory", "Oscar", "Peggy", "Sybil", "Trent", "Victor",
]
LAST_NAMES = [
    "Smith", "Jones", "Taylor", "Brown", "Williams", "Wilson", "Johnson",
    "Davies", "Robinson", "Wright", "Thompson", "Evans", "Walker", "White",
]


def load_creds():
    creds = {}
    path = os.path.expanduser("~/.config/evolution-jmap/stalwart-creds")
    if os.path.isfile(path):
        with open(path, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("#"):
                    continue
                k, _, v = line.partition("=")
                if k.strip() and v.strip():
                    creds[k.strip()] = v.strip().strip("\"'")
    url = os.environ.get("STALWART_URL") or creds.get("STALWART_URL")
    user = os.environ.get("STALWART_USER") or creds.get("STALWART_USER") or "admin"
    password = os.environ.get("STALWART_PASSWORD") or creds.get("STALWART_PASSWORD")
    if not url or not password:
        sys.exit("Error: STALWART_URL and STALWART_PASSWORD are required.")
    return url.rstrip("/"), user, password


class JmapSession:
    def __init__(self, base_url, user, password, timeout=30):
        self.base_url = base_url.rstrip("/")
        self.user = user
        self.password = password
        self.timeout = timeout
        self.auth = "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()
        session = self._http(self.base_url + "/.well-known/jmap")
        api_path = urllib.parse.urlsplit(session["apiUrl"]).path
        self.api_url = self.base_url + api_path
        self.primary = session.get("primaryAccounts", {})

    def _http(self, url, body=None):
        data = None if body is None else json.dumps(body).encode("utf-8")
        req = urllib.request.Request(
            url,
            data=data,
            headers={
                "Authorization": self.auth,
                "Content-Type": "application/json",
                "Accept": "application/json",
            },
        )
        with urllib.request.urlopen(req, timeout=self.timeout) as resp:
            raw = resp.read()
            return json.loads(raw) if raw else {}

    def call(self, caps, calls):
        payload = {
            "using": [CORE] + list(caps),
            "methodCalls": [[name, args, f"c{i}"] for i, (name, args) in enumerate(calls)],
        }
        res = self._http(self.api_url, payload)
        return res.get("methodResponses", [])


class ObservingRelay:
    """Loopback TCP relay to Stalwart that signals JMAP request and response events."""

    def __init__(self, target_host, target_port):
        self.target_host = target_host
        self.target_port = target_port
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        self.sock.listen(64)
        self.sock.settimeout(0.2)
        self.stop_event = threading.Event()
        self.lock = threading.Lock()
        self.req_count = 0
        self.resp_count = 0
        self.req_event = threading.Event()
        self.resp_event = threading.Event()
        self.thread = threading.Thread(target=self._accept_loop, daemon=True)
        self.thread.start()

    def reset_events(self):
        with self.lock:
            self.req_event.clear()
            self.resp_event.clear()

    def _accept_loop(self):
        while not self.stop_event.is_set():
            try:
                client_sock, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            t = threading.Thread(target=self._handle, args=(client_sock,), daemon=True)
            t.start()

    def _handle(self, client_sock):
        try:
            upstream = socket.create_connection((self.target_host, self.target_port), timeout=15)
        except OSError:
            client_sock.close()
            return

        def c2s():
            try:
                while not self.stop_event.is_set():
                    data = client_sock.recv(16384)
                    if not data:
                        break
                    if b"POST " in data or b"GET " in data:
                        with self.lock:
                            self.req_count += 1
                            self.req_event.set()
                    upstream.sendall(data)
            except OSError:
                pass
            finally:
                try:
                    upstream.shutdown(socket.SHUT_WR)
                except OSError:
                    pass

        def s2c():
            try:
                while not self.stop_event.is_set():
                    data = upstream.recv(16384)
                    if not data:
                        break
                    client_sock.sendall(data)
                    if b"HTTP/1." in data or b"methodResponses" in data:
                        with self.lock:
                            self.resp_count += 1
                            self.resp_event.set()
            except OSError:
                pass
            finally:
                try:
                    client_sock.shutdown(socket.SHUT_WR)
                except OSError:
                    pass

        t1 = threading.Thread(target=c2s, daemon=True)
        t2 = threading.Thread(target=s2c, daemon=True)
        t1.start()
        t2.start()
        t1.join()
        t2.join()
        try:
            client_sock.close()
        except OSError:
            pass
        try:
            upstream.close()
        except OSError:
            pass

    def close(self):
        self.stop_event.set()
        try:
            self.sock.close()
        except OSError:
            pass


def create_temp_account(base_url, admin_user, admin_pw):
    admin = JmapSession(base_url, admin_user, admin_pw)
    acc = admin.primary[ADMIN]
    stamp = f"{int(time.time())}-{os.getpid()}"
    domain_name = f"agy-killreplay-{stamp}.test"
    local_part = "killreplay"
    email = f"{local_part}@{domain_name}"
    user_pw = secrets.token_urlsafe(18)

    res = admin.call([ADMIN], [("x:Domain/set", {"accountId": acc, "create": {"d": {"name": domain_name, "enable": True}}})])
    domain_id = res[0][1]["created"]["d"]["id"]

    res = admin.call([ADMIN], [("x:Account/set", {"accountId": acc, "create": {"u": {"@type": "User", "name": local_part, "domainId": domain_id}}})])
    account_id = res[0][1]["created"]["u"]["id"]

    admin.call([ADMIN], [("x:Account/set", {"accountId": acc, "update": {account_id: {"credentials": {"0": {"@type": "Password", "secret": user_pw}}}}})])
    return admin, acc, domain_id, account_id, domain_name, email, user_pw


def cleanup_temp_account(admin, admin_acc, domain_id, account_id, domain_name):
    errors = []
    try:
        admin.call([ADMIN], [("x:Account/set", {"accountId": admin_acc, "destroy": [account_id]})])
    except Exception as e:
        errors.append(f"destroy account {account_id}: {e}")

    try:
        res = admin.call([ADMIN], [("x:Domain/set", {"accountId": admin_acc, "destroy": [domain_id]})])[0][1]
        not_destroyed = (res.get("notDestroyed") or {}).get(domain_id)
        if not_destroyed and not_destroyed.get("type") == "objectIsLinked":
            dkim_ids = [
                obj["id"]
                for obj in not_destroyed.get("linkedObjects", [])
                if obj.get("object") == "DkimSignature" and obj.get("id")
            ]
            if dkim_ids:
                admin.call([ADMIN], [("x:DkimSignature/set", {"accountId": admin_acc, "destroy": dkim_ids})])
            res2 = admin.call([ADMIN], [("x:Domain/set", {"accountId": admin_acc, "destroy": [domain_id]})])[0][1]
            if (res2.get("notDestroyed") or {}).get(domain_id):
                errors.append(f"destroy domain {domain_id} after dkim cleanup: {res2['notDestroyed']}")
        elif not_destroyed:
            errors.append(f"destroy domain {domain_id}: {not_destroyed}")
    except Exception as e:
        errors.append(f"destroy domain {domain_id}: {e}")

    try:
        acc_left = admin.call([ADMIN], [("x:Account/get", {"accountId": admin_acc, "ids": [account_id]})])[0][1].get("list", [])
        dom_left = admin.call([ADMIN], [("x:Domain/get", {"accountId": admin_acc, "ids": [domain_id]})])[0][1].get("list", [])
        if acc_left or dom_left:
            errors.append(f"leftover objects: accounts={acc_left}, domains={dom_left}")
    except Exception as e:
        errors.append(f"verify cleanup: {e}")
    return errors


def pre_seed_account(base_url, email, password, n_contacts, n_events, seed):
    rng = random.Random(seed)
    client = JmapSession(base_url, email, password)
    acc_contacts = client.primary[CONTACTS]
    acc_calendars = client.primary[CALENDARS]

    res = client.call(
        [CONTACTS, CALENDARS],
        [
            ("AddressBook/get", {"accountId": acc_contacts, "ids": None}),
            ("Calendar/get", {"accountId": acc_calendars, "ids": None}),
        ],
    )
    books = res[0][1].get("list", [])
    cals = res[1][1].get("list", [])

    if not books:
        r = client.call([CONTACTS], [("AddressBook/set", {"accountId": acc_contacts, "create": {"b0": {"name": "Contacts", "isDefault": True}}})])
        book_id = r[0][1]["created"]["b0"]["id"]
    else:
        default_books = [b for b in books if b.get("isDefault")]
        book_id = (default_books[0] if default_books else books[0])["id"]

    if not cals:
        r = client.call([CALENDARS], [("Calendar/set", {"accountId": acc_calendars, "create": {"c0": {"name": "Calendar", "isDefault": True}}})])
        cal_id = r[0][1]["created"]["c0"]["id"]
    else:
        default_cals = [c for c in cals if c.get("isDefault")]
        cal_id = (default_cals[0] if default_cals else cals[0])["id"]

    batch = 50
    for start in range(0, n_contacts, batch):
        create_map = {}
        for i in range(start, min(start + batch, n_contacts)):
            first = rng.choice(FIRST_NAMES)
            last = rng.choice(LAST_NAMES)
            create_map[f"seedc{i}"] = {
                "addressBookIds": {book_id: True},
                "name": {"full": f"Seed {first} {last} #{i}"},
                "emails": {"e1": {"address": f"seed.{i}.{first.lower()}@soak.test"}},
                "phones": {"p1": {"number": f"+1555{1000000 + i:07d}"}},
            }
        r = client.call([CONTACTS], [("ContactCard/set", {"accountId": acc_contacts, "create": create_map})])
        not_created = r[0][1].get("notCreated")
        if not_created:
            raise RuntimeError(f"pre-seed contacts failed: {not_created}")

    base_day = datetime.date(2026, 12, 10)
    for start in range(0, n_events, batch):
        create_map = {}
        for i in range(start, min(start + batch, n_events)):
            day = base_day + datetime.timedelta(days=(i % 20))
            hour = 8 + (i % 10)
            start_ts = f"{day.isoformat()}T{hour:02d}:00:00"
            freq = "daily" if (i % 2 == 0) else "weekly"
            ev = {
                "calendarIds": {cal_id: True},
                "@type": "Event",
                "title": f"Seed Event #{i}",
                "start": start_ts,
                "duration": "PT30M",
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": freq},
            }
            if i % 3 == 0:
                ov_day = day + datetime.timedelta(days=1)
                ov_ts = f"{ov_day.isoformat()}T{hour:02d}:00:00"
                ev["recurrenceOverrides"] = {
                    ov_ts: {
                        "title": f"Seed Event #{i} (Override)",
                        "duration": "PT45M",
                    }
                }
            create_map[f"seede{i}"] = ev
        r = client.call([CALENDARS], [("CalendarEvent/set", {"accountId": acc_calendars, "create": create_map})])
        not_created = r[0][1].get("notCreated")
        if not_created:
            raise RuntimeError(f"pre-seed events failed: {not_created}")

    return book_id, cal_id


def parse_ical_duration_secs(dur):
    if not dur:
        return None
    m = re.fullmatch(r"P(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?", dur.strip())
    if not m:
        return None
    w, d, h, mi, s = (int(x) if x else 0 for x in m.groups())
    return (((w * 7 + d) * 24 + h) * 60 + mi) * 60 + s


def normalize_ical_dt(raw):
    if not raw:
        return ""
    s = raw.strip()
    if s.endswith("Z"):
        s = s[:-1]
    s = s.replace("-", "").replace(":", "")
    return s[:15]


def fetch_server_contacts(base_url, email, password, book_id):
    client = JmapSession(base_url, email, password)
    acc = client.primary[CONTACTS]
    r = client.call([CONTACTS], [("ContactCard/get", {"accountId": acc, "ids": None})])[0][1]
    state = r.get("state")
    cards = [c for c in r.get("list", []) if (c.get("addressBookIds") or {}).get(book_id) is True]

    canonical = {}
    for card in cards:
        uid = card.get("id") or card.get("uid")
        name_obj = card.get("name") or {}
        fn = (name_obj.get("full") or "").strip()
        emails = sorted(
            (v.get("address") or "").strip().lower()
            for v in (card.get("emails") or {}).values()
            if isinstance(v, dict) and v.get("address")
        )
        phones = sorted(
            (v.get("number") or "").strip()
            for v in (card.get("phones") or {}).values()
            if isinstance(v, dict) and v.get("number")
        )
        obj = {"fn": fn, "emails": emails, "phones": phones}
        digest = hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        canonical[uid] = {"hash": digest, "data": obj}
    return state, canonical


def fetch_server_events(base_url, email, password, cal_id):
    client = JmapSession(base_url, email, password)
    acc = client.primary[CALENDARS]
    r = client.call([CALENDARS], [("CalendarEvent/get", {"accountId": acc, "ids": None})])[0][1]
    state = r.get("state")
    events = [ev for ev in r.get("list", []) if (ev.get("calendarIds") or {}).get(cal_id) is True]

    canonical = {}
    for ev in events:
        uid = ev.get("id") or ev.get("uid")
        title = (ev.get("title") or "").strip()
        dtstart = normalize_ical_dt(ev.get("start") or "")
        dur_secs = parse_ical_duration_secs(ev.get("duration") or "")
        rrule = ev.get("recurrenceRule")
        freq = (rrule.get("frequency") or "").upper() if isinstance(rrule, dict) else ""
        overrides = []
        for ov_key, ov_val in sorted((ev.get("recurrenceOverrides") or {}).items()):
            if not isinstance(ov_val, dict):
                continue
            if ov_val.get("excluded") is True:
                continue
            ov_title = (ov_val.get("title") if "title" in ov_val else title) or ""
            ov_dur = parse_ical_duration_secs(ov_val.get("duration") if "duration" in ov_val else (ev.get("duration") or ""))
            overrides.append({
                "recurrence_id": normalize_ical_dt(ov_key),
                "summary": ov_title.strip(),
                "duration_secs": ov_dur,
            })
        overrides.sort(key=lambda x: x["recurrence_id"])
        obj = {
            "master": {
                "summary": title,
                "dtstart": dtstart,
                "duration_secs": dur_secs,
                "rrule_freq": freq,
            },
            "overrides": overrides,
        }
        digest = hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        canonical[uid] = {"hash": digest, "data": obj}
    return state, canonical


def compute_manifest_hash(canonical_map):
    pairs = [[uid, entry["hash"]] for uid, entry in sorted(canonical_map.items())]
    return hashlib.sha256(json.dumps(pairs, separators=(",", ":")).encode()).hexdigest()


def compare_maps(server_map, cache_map):
    server_uids = set(server_map.keys())
    cache_uids = set(cache_map.keys())
    missing = sorted(server_uids - cache_uids)
    extra = sorted(cache_uids - server_uids)
    content_diffs = []
    for uid in sorted(server_uids & cache_uids):
        if server_map[uid]["hash"] != cache_map[uid]["hash"]:
            content_diffs.append({
                "uid": uid,
                "server_hash": server_map[uid]["hash"],
                "cache_hash": cache_map[uid]["hash"],
                "server": server_map[uid]["data"],
                "cache": cache_map[uid]["data"],
            })
    return {
        "server_count": len(server_uids),
        "cache_count": len(cache_uids),
        "missing_in_cache": missing,
        "extra_in_cache": extra,
        "content_mismatches": content_diffs,
        "server_manifest_hash": compute_manifest_hash(server_map),
        "cache_manifest_hash": compute_manifest_hash(cache_map),
        "exact_match": (not missing and not extra and not content_diffs),
    }


SESSION_DRIVER_CODE = r'''
import hashlib
import json
import os
import random
import re
import signal
import sqlite3
import subprocess
import sys
import time

import gi
gi.require_version("EDataServer", "1.2")
gi.require_version("EBook", "1.2")
gi.require_version("ECal", "2.0")
from gi.repository import EDataServer, EBook, ECal, EBookContacts, ICalGLib, GLib

KIND = sys.argv[1]
CFG_PATH = sys.argv[2]
OUT_PATH = sys.argv[3]

with open(CFG_PATH, encoding="utf-8") as f:
    CFG = json.load(f)

RUNTIME_DIR = os.environ["XDG_RUNTIME_DIR"]
CACHE_DIR = os.environ["XDG_CACHE_HOME"]
FACTORY_BIN = "evolution-addressbook-factory" if KIND == "book" else "evolution-calendar-factory"
SOURCE_UID = CFG["source_uid"]
RELAY_STATE_PATH = CFG["relay_state_path"]
SOAK_LOG_PATH = CFG["soak_log_path"]
KILLS = CFG["kills"]
SEED = CFG["seed"]
PASSWORD = CFG["password"]


def find_session_pids(needle):
    marker = f"XDG_RUNTIME_DIR={RUNTIME_DIR}".encode()
    needle_b = needle.encode()
    out = []
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        pid = int(entry)
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as f:
                cmd = f.read()
            if needle_b not in cmd:
                continue
            with open(f"/proc/{pid}/environ", "rb") as f:
                env = f.read()
            if marker in env.split(b"\x00"):
                out.append(pid)
        except OSError:
            continue
    return out


def wait_pid_gone(pid, timeout=10.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        except PermissionError:
            return True
        time.sleep(0.01)
    return False


def wait_factory_appeared(prev_pids, timeout=15.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        pids = [p for p in find_session_pids(FACTORY_BIN) if p not in prev_pids]
        if pids:
            return pids[0]
        time.sleep(0.005)
    return None


def find_cache_db():
    sub = "addressbook" if KIND == "book" else "calendar"
    base = os.path.join(CACHE_DIR, "evolution", sub)
    if not os.path.isdir(base):
        return None
    for root, _, files in os.walk(base):
        if "cache.db" in files:
            return os.path.join(root, "cache.db")
    return None


def inspect_cache_db():
    db_path = find_cache_db()
    if not db_path or not os.path.isfile(db_path):
        return {"exists": False, "path": db_path, "size": 0, "wal": False, "journal": False, "sync_tag": None, "integrity": None}
    info = {
        "exists": True,
        "path": db_path,
        "size": os.path.getsize(db_path),
        "wal": os.path.isfile(db_path + "-wal"),
        "journal": os.path.isfile(db_path + "-journal"),
        "sync_tag": None,
        "integrity": None,
    }
    try:
        con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2.0)
        try:
            cur = con.execute("PRAGMA integrity_check")
            info["integrity"] = [row[0] for row in cur.fetchall()]
            key_name = "user::ebmb::sync-tag" if KIND == "book" else "user::ecmb::sync-tag"
            cur = con.execute("SELECT value FROM ECacheKeys WHERE key = ?", (key_name,))
            row = cur.fetchone()
            info["sync_tag"] = row[0] if row else None
        finally:
            con.close()
    except Exception as e:
        info["integrity_error"] = str(e)
    return info


def count_soak_actions():
    if not os.path.isfile(SOAK_LOG_PATH):
        return 0
    prefix = "contact_" if KIND == "book" else "event_"
    n = 0
    try:
        with open(SOAK_LOG_PATH, encoding="utf-8") as f:
            for line in f:
                if f'"action": "{prefix}' in line:
                    n += 1
    except OSError:
        pass
    return n


def read_relay_counts():
    try:
        with open(RELAY_STATE_PATH, encoding="utf-8") as f:
            return json.load(f)
    except Exception:
        return {"req": 0, "resp": 0}


WORKER_CODE = r"""
import os, sys, time
import gi
gi.require_version("EDataServer", "1.2")
gi.require_version("EBook", "1.2")
gi.require_version("ECal", "2.0")
from gi.repository import EDataServer, EBook, ECal, GLib

kind = sys.argv[1]
uid = sys.argv[2]
mode = sys.argv[3]
soak_log = sys.argv[4]

def count_actions():
    if not os.path.isfile(soak_log):
        return 0
    prefix = "contact_" if kind == "book" else "event_"
    n = 0
    try:
        with open(soak_log, encoding="utf-8") as f:
            for line in f:
                if f'"action": "{prefix}' in line:
                    n += 1
    except OSError:
        pass
    return n

def wait_connected(src, timeout=15.0):
    ctx = GLib.MainContext.default()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if src.get_connection_status() == EDataServer.SourceConnectionStatus.CONNECTED:
            return True
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.01)
    return src.get_connection_status() == EDataServer.SourceConnectionStatus.CONNECTED

reg = EDataServer.SourceRegistry.new_sync(None)
src = reg.ref_source(uid)
if src is None:
    sys.stderr.write(f"source {uid} not found\n")
    sys.exit(2)

print("PHASE=connect", flush=True)
if kind == "book":
    client = EBook.BookClient.connect_sync(src, 0xFFFFFFFF, None)
else:
    client = ECal.Client.connect_sync(src, ECal.ClientSourceType.EVENTS, 0xFFFFFFFF, None)

wait_connected(src, timeout=15.0)
print("PHASE=connected", flush=True)

if mode == "commit_then_refresh":
    client.refresh_sync(None)
    print("PHASE=committed", flush=True)

if mode in ("commit_then_refresh", "wait_mut_then_refresh"):
    # Wait for fresh server mutations after connect so refresh_sync pulls a real delta.
    target = count_actions() + 2
    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline and count_actions() < target:
        time.sleep(0.04)

print("PHASE=refresh", flush=True)
client.refresh_sync(None)
print("PHASE=done", flush=True)
"""


def unfold_lines(text):
    raw = text.replace("\r\n", "\n").split("\n")
    out = []
    for line in raw:
        if line.startswith((" ", "\t")) and out:
            out[-1] += line[1:]
        else:
            out.append(line)
    return out


def parse_vcard_canonical(vcard_text):
    uid = ""
    fn = ""
    emails = []
    phones = []
    for line in unfold_lines(vcard_text):
        if ":" not in line:
            continue
        head, val = line.split(":", 1)
        prop = head.split(";", 1)[0].upper()
        if prop == "UID":
            uid = val.strip()
        elif prop == "FN":
            fn = val.strip()
        elif prop == "EMAIL":
            v = val.strip().lower()
            if v:
                emails.append(v)
        elif prop == "TEL":
            v = val.strip()
            if v:
                phones.append(v)
    obj = {"fn": fn, "emails": sorted(emails), "phones": sorted(phones)}
    digest = hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    return uid, {"hash": digest, "data": obj}


def parse_ical_duration_secs(dur):
    if not dur:
        return None
    m = re.fullmatch(r"P(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?", dur.strip())
    if not m:
        return None
    w, d, h, mi, s = (int(x) if x else 0 for x in m.groups())
    return (((w * 7 + d) * 24 + h) * 60 + mi) * 60 + s


def normalize_ical_dt(raw):
    if not raw:
        return ""
    s = raw.strip()
    if s.endswith("Z"):
        s = s[:-1]
    s = s.replace("-", "").replace(":", "")
    return s[:15]


def parse_dt_to_epoch(dt_str):
    s = normalize_ical_dt(dt_str)
    if len(s) < 15:
        return None
    try:
        return time.mktime(time.strptime(s, "%Y%m%dT%H%M%S"))
    except ValueError:
        return None


def parse_vevent_fields(ical_text):
    uid = ""
    summary = ""
    dtstart = ""
    dtend = ""
    duration = ""
    rrule_freq = ""
    recurrence_id = ""
    in_vevent = False
    depth_other = 0
    for line in unfold_lines(ical_text):
        u = line.strip().upper()
        if u == "BEGIN:VEVENT":
            in_vevent = True
            continue
        if u == "END:VEVENT":
            in_vevent = False
            continue
        if in_vevent and u.startswith("BEGIN:"):
            depth_other += 1
            continue
        if in_vevent and u.startswith("END:"):
            depth_other = max(0, depth_other - 1)
            continue
        if not in_vevent or depth_other > 0:
            continue
        if ":" not in line:
            continue
        head, val = line.split(":", 1)
        prop = head.split(";", 1)[0].upper()
        if prop == "UID":
            uid = val.strip()
        elif prop == "SUMMARY":
            summary = val.strip()
        elif prop == "DTSTART":
            dtstart = normalize_ical_dt(val)
        elif prop == "DTEND":
            dtend = normalize_ical_dt(val)
        elif prop == "DURATION":
            duration = val.strip()
        elif prop == "RECURRENCE-ID":
            recurrence_id = normalize_ical_dt(val)
        elif prop == "RRULE":
            for part in val.strip().split(";"):
                k, _, v = part.partition("=")
                if k.upper() == "FREQ":
                    rrule_freq = v.upper()
    dur_secs = parse_ical_duration_secs(duration)
    if dur_secs is None and dtstart and dtend:
        t0 = parse_dt_to_epoch(dtstart)
        t1 = parse_dt_to_epoch(dtend)
        if t0 is not None and t1 is not None:
            dur_secs = int(round(t1 - t0))
    return {
        "uid": uid,
        "summary": summary,
        "dtstart": dtstart,
        "duration_secs": dur_secs,
        "rrule_freq": rrule_freq,
        "recurrence_id": recurrence_id,
    }


def wait_for_connected(src, timeout=20.0):
    ctx = GLib.MainContext.default()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if src.get_connection_status() == EDataServer.SourceConnectionStatus.CONNECTED:
            return True
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.01)
    return src.get_connection_status() == EDataServer.SourceConnectionStatus.CONNECTED


def recovery_and_dump():
    reg = EDataServer.SourceRegistry.new_sync(None)
    src = reg.ref_source(SOURCE_UID)
    if src is None:
        raise RuntimeError(f"source {SOURCE_UID} missing on recovery")
    t0 = time.monotonic()
    if KIND == "book":
        client = EBook.BookClient.connect_sync(src, 0xFFFFFFFF, None)
        if not wait_for_connected(src, timeout=20.0):
            raise RuntimeError(f"book source did not reach CONNECTED on recovery: {src.get_connection_status()}")
        client.refresh_sync(None)
        ok, contacts = client.get_contacts_sync("#t", None)
        if not ok:
            raise RuntimeError("get_contacts_sync returned False")
        fmt30 = getattr(EBookContacts.VCardFormat, "30")
        items = {}
        for c in contacts:
            uid, entry = parse_vcard_canonical(c.to_string(fmt30))
            items[uid] = entry
        elapsed = time.monotonic() - t0
        return elapsed, items
    else:
        client = ECal.Client.connect_sync(src, ECal.ClientSourceType.EVENTS, 0xFFFFFFFF, None)
        if not wait_for_connected(src, timeout=20.0):
            raise RuntimeError(f"cal source did not reach CONNECTED on recovery: {src.get_connection_status()}")
        client.refresh_sync(None)
        ok, comps = client.get_object_list_sync("#t", None)
        if not ok:
            raise RuntimeError("get_object_list_sync returned False")
        grouped = {}
        for ic in comps:
            f = parse_vevent_fields(ic.as_ical_string())
            uid = f["uid"]
            g = grouped.setdefault(uid, {"master": None, "overrides": []})
            if f["recurrence_id"]:
                g["overrides"].append({
                    "recurrence_id": f["recurrence_id"],
                    "summary": f["summary"],
                    "duration_secs": f["duration_secs"],
                })
            else:
                g["master"] = {
                    "summary": f["summary"],
                    "dtstart": f["dtstart"],
                    "duration_secs": f["duration_secs"],
                    "rrule_freq": f["rrule_freq"],
                }
        items = {}
        for uid, g in grouped.items():
            g["overrides"].sort(key=lambda x: x["recurrence_id"])
            obj = {"master": g["master"], "overrides": g["overrides"]}
            digest = hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
            items[uid] = {"hash": digest, "data": obj}
        elapsed = time.monotonic() - t0
        return elapsed, items


def main():
    # Unlock gnome-keyring-daemon on the private bus.
    kr = subprocess.run(
        ["gnome-keyring-daemon", "--daemonize", "--unlock", "--components=secrets"],
        input=b"\n",
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if kr.returncode != 0:
        raise RuntimeError(f"gnome-keyring-daemon unlock failed: {kr.stderr.decode()}")

    try:
        # Store password once in the session keyring.
        reg = EDataServer.SourceRegistry.new_sync(None)
        src = reg.ref_source(SOURCE_UID)
        if src is None:
            raise RuntimeError(f"source {SOURCE_UID} not found in registry")
        src.store_password_sync(PASSWORD, True, None)

        # Start soak-load.py in the background mutating the account.
        soak_stderr = open(CFG["soak_stderr_path"], "w", encoding="utf-8")
        soak_proc = subprocess.Popen(
            [
                sys.executable,
                CFG["soak_load_py"],
                "--url", CFG["stalwart_url"],
                "--user", CFG["user"],
                "--password", PASSWORD,
                "--rate", str(CFG["rate"]),
                "--duration", "3600",
                "--seed", str(SEED),
                "--log", SOAK_LOG_PATH,
                "--verbose",
            ],
            stdout=subprocess.PIPE,
            stderr=soak_stderr,
        )

        # Wait briefly for soak-load.py to start logging mutations.
        wait_deadline = time.monotonic() + 20.0
        while time.monotonic() < wait_deadline and count_soak_actions() < 1:
            if soak_proc.poll() is not None:
                raise RuntimeError(f"soak-load.py exited early with {soak_proc.returncode}")
            time.sleep(0.1)

        rng = random.Random(SEED + (100 if KIND == "book" else 200))
        rounds_log = []
        distinct_pids = set()
        mid_sync_kills = 0
        post_sync_kills = 0
        strategy_counts = {}
        seen_sync_tags = set()

        try:
            for r_idx in range(1, KILLS + 1):
                if soak_proc.poll() is not None:
                    raise RuntimeError(f"soak-load.py exited prematurely during round {r_idx}")

                # Ensure fresh server mutations occurred since last round for warm rounds.
                if r_idx >= 10:
                    target_actions = count_soak_actions() + 1
                    mut_deadline = time.monotonic() + 2.5
                    while time.monotonic() < mut_deadline and count_soak_actions() < target_actions:
                        time.sleep(0.05)

                # Choose round mode and kill strategy.
                if r_idx <= 8:
                    mode = "normal"
                    strategy = rng.choice(["cold_mid_request", "cold_post_response", "cold_jitter"])
                elif r_idx == 9:
                    mode = "commit_then_refresh"
                    strategy = "warm_post_response"
                else:
                    strategy = rng.choice([
                        "warm_mid_request",
                        "warm_post_response",
                        "warm_refresh_jitter",
                        "warm_connect_jitter",
                    ])
                    if r_idx % 6 == 0 and strategy != "warm_connect_jitter":
                        mode = "commit_then_refresh"
                    elif strategy != "warm_connect_jitter":
                        mode = "wait_mut_then_refresh"
                    else:
                        mode = "normal"
                strategy_counts[strategy] = strategy_counts.get(strategy, 0) + 1

                # Make sure no stale factory process exists before spawning the worker.
                for stale_pid in find_session_pids(FACTORY_BIN):
                    try:
                        os.kill(stale_pid, signal.SIGKILL)
                        wait_pid_gone(stale_pid, 5.0)
                    except ProcessLookupError:
                        pass

                relay_before = read_relay_counts()
                worker = subprocess.Popen(
                    [sys.executable, "-c", WORKER_CODE, KIND, SOURCE_UID, mode, SOAK_LOG_PATH],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )

                phases_seen = []
                factory_pid = None
                delay_ms = 0.0

                def read_until_phase(target_phase, timeout=15.0):
                    import select
                    deadline = time.monotonic() + timeout
                    while time.monotonic() < deadline:
                        if worker.poll() is not None:
                            return False
                        rlist, _, _ = select.select([worker.stdout], [], [], 0.02)
                        if rlist:
                            line = worker.stdout.readline()
                            if not line:
                                return False
                            line = line.strip()
                            if line.startswith("PHASE="):
                                p = line.split("=", 1)[1]
                                phases_seen.append(p)
                                if p == target_phase or p == "done":
                                    return p == target_phase
                    return False

                if strategy in ("cold_mid_request", "cold_post_response", "cold_jitter", "warm_connect_jitter"):
                    read_until_phase("connect", timeout=10.0)
                    factory_pid = wait_factory_appeared(set(), timeout=15.0)
                    if strategy == "cold_mid_request":
                        t_w = time.monotonic() + 5.0
                        while time.monotonic() < t_w and read_relay_counts()["req"] <= relay_before["req"]:
                            if worker.poll() is not None:
                                break
                            time.sleep(0.002)
                        delay_ms = rng.uniform(1.0, 35.0)
                    elif strategy == "cold_post_response":
                        t_w = time.monotonic() + 5.0
                        while time.monotonic() < t_w and read_relay_counts()["resp"] <= relay_before["resp"]:
                            if worker.poll() is not None:
                                break
                            time.sleep(0.002)
                        delay_ms = rng.uniform(0.0, 25.0)
                    elif strategy == "cold_jitter":
                        delay_ms = rng.uniform(10.0, 180.0)
                    else:
                        delay_ms = rng.uniform(5.0, 100.0)
                    time.sleep(delay_ms / 1000.0)
                else:
                    # Wait for refresh phase (after connect and optional commit).
                    got_refresh = read_until_phase("refresh", timeout=20.0)
                    factory_pid = wait_factory_appeared(set(), timeout=5.0)
                    relay_at_refresh = read_relay_counts()
                    if got_refresh and strategy == "warm_mid_request":
                        t_w = time.monotonic() + 3.0
                        while time.monotonic() < t_w and read_relay_counts()["req"] <= relay_at_refresh["req"]:
                            if worker.poll() is not None:
                                break
                            time.sleep(0.001)
                        delay_ms = rng.uniform(0.0, 10.0)
                    elif got_refresh and strategy == "warm_post_response":
                        t_w = time.monotonic() + 3.0
                        while time.monotonic() < t_w and read_relay_counts()["resp"] <= relay_at_refresh["resp"]:
                            if worker.poll() is not None:
                                break
                            time.sleep(0.001)
                        delay_ms = rng.uniform(0.0, 8.0)
                    else:
                        delay_ms = rng.uniform(1.0, 45.0)
                    time.sleep(delay_ms / 1000.0)

                if factory_pid is None:
                    pids_now = find_session_pids(FACTORY_BIN)
                    factory_pid = pids_now[0] if pids_now else None

                killed = False
                if factory_pid is not None:
                    try:
                        os.kill(factory_pid, signal.SIGKILL)
                        killed = True
                        distinct_pids.add(factory_pid)
                    except ProcessLookupError:
                        pass
                    wait_pid_gone(factory_pid, timeout=10.0)

                try:
                    out_rest, err_rest = worker.communicate(timeout=15.0)
                except subprocess.TimeoutExpired:
                    worker.kill()
                    out_rest, err_rest = worker.communicate()

                for line in out_rest.splitlines():
                    line = line.strip()
                    if line.startswith("PHASE="):
                        phases_seen.append(line.split("=", 1)[1])

                mid_sync = ("done" not in phases_seen)
                if mid_sync:
                    mid_sync_kills += 1
                else:
                    post_sync_kills += 1

                # Ensure every factory instance on this session is gone before next round.
                for leftover in find_session_pids(FACTORY_BIN):
                    try:
                        os.kill(leftover, signal.SIGKILL)
                        wait_pid_gone(leftover, 5.0)
                    except ProcessLookupError:
                        pass

                db_snap = inspect_cache_db()
                if db_snap.get("sync_tag"):
                    seen_sync_tags.add(db_snap["sync_tag"])

                rounds_log.append({
                    "round": r_idx,
                    "mode": mode,
                    "strategy": strategy,
                    "factory_pid": factory_pid,
                    "killed": killed,
                    "delay_ms": round(delay_ms, 2),
                    "worker_rc": worker.returncode,
                    "phases": phases_seen,
                    "mid_sync": mid_sync,
                    "cache_size": db_snap.get("size", 0),
                    "wal": db_snap.get("wal", False),
                    "journal": db_snap.get("journal", False),
                    "sync_tag": db_snap.get("sync_tag"),
                })
                if r_idx % 10 == 0 or r_idx == 1 or r_idx == KILLS:
                    sys.stderr.write(
                        f"[{KIND}] round {r_idx}/{KILLS} strategy={strategy} pid={factory_pid} "
                        f"mid_sync={mid_sync} sync_tag={db_snap.get('sync_tag')} soak_ops={count_soak_actions()}\n"
                    )
        finally:
            # Stop soak-load.py gracefully so server state settles.
            if soak_proc.poll() is None:
                soak_proc.terminate()
                try:
                    soak_proc.wait(timeout=15.0)
                except subprocess.TimeoutExpired:
                    soak_proc.kill()
                    soak_proc.wait()
            soak_stderr.close()

        # Check SQLite integrity immediately after the 50th SIGKILL (before recovery).
        db_before_recovery = inspect_cache_db()

        # Perform one clean recovery sync on the surviving cache and dump all cached items.
        recovery_sec, cache_items = recovery_and_dump()

        # Check SQLite integrity and sync-tag after recovery.
        db_after_recovery = inspect_cache_db()

        # Parse soak-load.py summary if written.
        soak_summary = None
        if os.path.isfile(SOAK_LOG_PATH):
            with open(SOAK_LOG_PATH, encoding="utf-8") as f:
                for line in f:
                    try:
                        rec = json.loads(line)
                        if rec.get("type") == "summary":
                            soak_summary = rec
                    except json.JSONDecodeError:
                        pass

        result = {
            "kind": KIND,
            "kills_requested": KILLS,
            "kills_delivered": sum(1 for r in rounds_log if r["killed"]),
            "distinct_factory_pids": len(distinct_pids),
            "mid_sync_kills": mid_sync_kills,
            "post_sync_kills": post_sync_kills,
            "strategy_counts": strategy_counts,
            "distinct_sync_tags_observed": len(seen_sync_tags),
            "db_before_recovery": db_before_recovery,
            "recovery_sec": round(recovery_sec, 3),
            "db_after_recovery": db_after_recovery,
            "soak_summary": soak_summary,
            "cache_items": cache_items,
            "rounds": rounds_log,
        }
        with open(OUT_PATH, "w", encoding="utf-8") as f:
            json.dump(result, f, indent=2)
    finally:
        for kpid in find_session_pids("gnome-keyring-daemon"):
            try:
                os.kill(kpid, signal.SIGTERM)
                wait_pid_gone(kpid, 5.0)
            except ProcessLookupError:
                pass


if __name__ == "__main__":
    main()
'''


def run_factory_phase(kind, module_path, relay, stalwart_url, email, password, kills, seed, rate, soak_load_py, scratch_root):
    phase_dir = os.path.join(scratch_root, f"phase-{kind}")
    os.makedirs(phase_dir, exist_ok=True)

    xdg_config = os.path.join(phase_dir, "config")
    xdg_data = os.path.join(phase_dir, "data")
    xdg_cache = os.path.join(phase_dir, "cache")
    xdg_runtime = os.path.join(phase_dir, "runtime")
    sources_dir = os.path.join(xdg_config, "evolution", "sources")
    mod_dir = os.path.join(phase_dir, "modules")
    for d in (xdg_config, xdg_data, xdg_cache, xdg_runtime, sources_dir, mod_dir):
        os.makedirs(d, exist_ok=True)
    os.chmod(xdg_runtime, 0o700)

    source_uid = f"jmap-kill-replay-{kind}"
    if kind == "book":
        staged_name = "libebookbackendjmap.so"
        mod_env = "EDS_ADDRESS_BOOK_MODULES"
        group = "[Address Book]\nBackendName=jmap\n"
    else:
        staged_name = "libecalbackendjmap.so"
        mod_env = "EDS_CALENDAR_MODULES"
        group = "[Calendar]\nBackendName=jmap\n"
    shutil.copy2(module_path, os.path.join(mod_dir, staged_name))

    keyfile = (
        f"[Data Source]\n"
        f"DisplayName=JMAP kill-replay {kind}\n"
        f"Enabled=true\n\n"
        f"{group}\n"
        f"[Authentication]\n"
        f"Host=127.0.0.1\n"
        f"Port={relay.port}\n"
        f"User={email}\n\n"
        f"[Security]\n"
        f"Method=none\n"
    )
    with open(os.path.join(sources_dir, f"{source_uid}.source"), "w", encoding="utf-8") as f:
        f.write(keyfile)

    driver_path = os.path.join(phase_dir, "driver.py")
    with open(driver_path, "w", encoding="utf-8") as f:
        f.write(SESSION_DRIVER_CODE)

    relay_state_path = os.path.join(phase_dir, "relay-state.json")
    stop_relay_writer = threading.Event()

    def write_relay_state():
        last = (-1, -1)
        while not stop_relay_writer.is_set():
            with relay.lock:
                cur = (relay.req_count, relay.resp_count)
            if cur != last:
                tmp = relay_state_path + ".tmp"
                with open(tmp, "w", encoding="utf-8") as fp:
                    json.dump({"req": cur[0], "resp": cur[1]}, fp)
                os.replace(tmp, relay_state_path)
                last = cur
            time.sleep(0.002)

    rw_thread = threading.Thread(target=write_relay_state, daemon=True)
    rw_thread.start()

    cfg_path = os.path.join(phase_dir, "cfg.json")
    out_path = os.path.join(phase_dir, "result.json")
    cfg = {
        "source_uid": source_uid,
        "relay_state_path": relay_state_path,
        "soak_log_path": os.path.join(phase_dir, "soak.jsonl"),
        "soak_stderr_path": os.path.join(phase_dir, "soak.stderr"),
        "soak_load_py": soak_load_py,
        "stalwart_url": stalwart_url,
        "user": email,
        "password": password,
        "kills": kills,
        "seed": seed,
        "rate": rate,
    }
    with open(cfg_path, "w", encoding="utf-8") as f:
        json.dump(cfg, f)

    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "LC_ALL": "C",
        "HOME": phase_dir,
        "XDG_CONFIG_HOME": xdg_config,
        "XDG_DATA_HOME": xdg_data,
        "XDG_CACHE_HOME": xdg_cache,
        "XDG_RUNTIME_DIR": xdg_runtime,
        "JMAP_LIVE_SERVER_REBASE_URLS": "1",
        mod_env: mod_dir,
    }

    try:
        proc = subprocess.run(
            ["dbus-run-session", "--", sys.executable, driver_path, kind, cfg_path, out_path],
            env=env,
            timeout=1800,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"phase {kind} exited with status {proc.returncode}")
        with open(out_path, encoding="utf-8") as f:
            return json.load(f)
    finally:
        stop_relay_writer.set()
        rw_thread.join(timeout=2.0)


def main():
    stalwart_url, admin_user, admin_pw = load_creds()
    kills = int(os.environ["KILLS"])
    seed = int(os.environ["SEED"])
    rate = float(os.environ["RATE"])
    pre_contacts = int(os.environ["PRE_SEED_CONTACTS"])
    pre_events = int(os.environ["PRE_SEED_EVENTS"])
    soak_load_py = os.environ["SOAK_LOAD_PY"]
    book_module = os.environ["BOOK_MODULE"]
    cal_module = os.environ["CAL_MODULE"]
    report_json = os.environ.get("REPORT_JSON")
    keep_scratch = os.environ.get("KEEP_SCRATCH", "0") == "1"

    parsed = urllib.parse.urlsplit(stalwart_url)
    target_host = parsed.hostname
    target_port = parsed.port or (443 if parsed.scheme == "https" else 80)

    scratch_root = tempfile.mkdtemp(prefix="jmap-kill-replay-")
    relay = ObservingRelay(target_host, target_port)

    admin = None
    admin_acc = domain_id = account_id = domain_name = None
    cleanup_errors = []

    try:
        print(f"Creating dedicated test account on {stalwart_url}...", flush=True)
        admin, admin_acc, domain_id, account_id, domain_name, email, user_pw = create_temp_account(
            stalwart_url, admin_user, admin_pw
        )
        print(f"Account created: {email} (domain={domain_id}, account={account_id})", flush=True)

        print(f"Pre-seeding {pre_contacts} contacts and {pre_events} recurring events...", flush=True)
        book_id, cal_id = pre_seed_account(stalwart_url, email, user_pw, pre_contacts, pre_events, seed)
        print(f"Pre-seed complete (book_id={book_id}, cal_id={cal_id}).", flush=True)

        print(f"\n=== Phase 1: Address book factory ({kills} SIGKILL rounds) ===", flush=True)
        book_res = run_factory_phase(
            "book", book_module, relay, stalwart_url, email, user_pw,
            kills, seed, rate, soak_load_py, scratch_root
        )
        server_book_state, server_contacts = fetch_server_contacts(stalwart_url, email, user_pw, book_id)
        book_cmp = compare_maps(server_contacts, book_res["cache_items"])
        book_res["server_state"] = server_book_state
        book_res["comparison"] = book_cmp
        book_res.pop("cache_items", None)
        print(
            f"[book] kills={book_res['kills_delivered']}/{kills} "
            f"mid_sync={book_res['mid_sync_kills']} pids={book_res['distinct_factory_pids']} "
            f"sqlite_pre={book_res['db_before_recovery'].get('integrity')} "
            f"sqlite_post={book_res['db_after_recovery'].get('integrity')} "
            f"uids={book_cmp['cache_count']}/{book_cmp['server_count']} "
            f"missing={len(book_cmp['missing_in_cache'])} extra={len(book_cmp['extra_in_cache'])} "
            f"content_mismatches={len(book_cmp['content_mismatches'])} "
            f"manifest_match={book_cmp['server_manifest_hash'] == book_cmp['cache_manifest_hash']} "
            f"sync_tag={book_res['db_after_recovery'].get('sync_tag')}/{server_book_state}",
            flush=True,
        )

        print(f"\n=== Phase 2: Calendar factory ({kills} SIGKILL rounds) ===", flush=True)
        cal_res = run_factory_phase(
            "cal", cal_module, relay, stalwart_url, email, user_pw,
            kills, seed + 1, rate, soak_load_py, scratch_root
        )
        server_cal_state, server_events = fetch_server_events(stalwart_url, email, user_pw, cal_id)
        cal_cmp = compare_maps(server_events, cal_res["cache_items"])
        cal_res["server_state"] = server_cal_state
        cal_res["comparison"] = cal_cmp
        cal_res.pop("cache_items", None)
        print(
            f"[cal]  kills={cal_res['kills_delivered']}/{kills} "
            f"mid_sync={cal_res['mid_sync_kills']} pids={cal_res['distinct_factory_pids']} "
            f"sqlite_pre={cal_res['db_before_recovery'].get('integrity')} "
            f"sqlite_post={cal_res['db_after_recovery'].get('integrity')} "
            f"uids={cal_cmp['cache_count']}/{cal_cmp['server_count']} "
            f"missing={len(cal_cmp['missing_in_cache'])} extra={len(cal_cmp['extra_in_cache'])} "
            f"content_mismatches={len(cal_cmp['content_mismatches'])} "
            f"manifest_match={cal_cmp['server_manifest_hash'] == cal_cmp['cache_manifest_hash']} "
            f"sync_tag={cal_res['db_after_recovery'].get('sync_tag')}/{server_cal_state}",
            flush=True,
        )

        summary = {
            "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "stalwart_url": stalwart_url,
            "account": email,
            "domain_id": domain_id,
            "account_id": account_id,
            "kills_per_factory": kills,
            "seed": seed,
            "rate": rate,
            "pre_seed_contacts": pre_contacts,
            "pre_seed_events": pre_events,
            "book": book_res,
            "cal": cal_res,
        }
    finally:
        relay.close()
        if admin is not None and domain_id and account_id:
            print(f"\nCleaning up account {email}...", flush=True)
            cleanup_errors = cleanup_temp_account(admin, admin_acc, domain_id, account_id, domain_name)
            if cleanup_errors:
                print(f"Cleanup warnings: {cleanup_errors}", file=sys.stderr, flush=True)
            else:
                print("Account, DKIM keys, and domain removed cleanly.", flush=True)
        if not keep_scratch:
            shutil.rmtree(scratch_root, ignore_errors=True)

    summary["cleanup_errors"] = cleanup_errors
    if report_json:
        with open(report_json, "w", encoding="utf-8") as f:
            json.dump(summary, f, indent=2)
        print(f"Wrote JSON report to {report_json}", flush=True)

    failed = False
    for label, res in (("book", summary["book"]), ("cal", summary["cal"])):
        cmp_data = res["comparison"]
        if res["kills_delivered"] < kills:
            print(f"FAIL [{label}]: only {res['kills_delivered']}/{kills} kills delivered", file=sys.stderr)
            failed = True
        pre_ok = res["db_before_recovery"].get("integrity") in (None, ["ok"])
        post_ok = res["db_after_recovery"].get("integrity") == ["ok"]
        if not pre_ok or not post_ok:
            print(f"FAIL [{label}]: sqlite integrity check failed (pre={res['db_before_recovery'].get('integrity')}, post={res['db_after_recovery'].get('integrity')})", file=sys.stderr)
            failed = True
        if not cmp_data["exact_match"]:
            print(f"FAIL [{label}]: cache vs server mismatch!", file=sys.stderr)
            if cmp_data["missing_in_cache"]:
                print(f"  missing_in_cache ({len(cmp_data['missing_in_cache'])}): {cmp_data['missing_in_cache'][:5]}", file=sys.stderr)
            if cmp_data["extra_in_cache"]:
                print(f"  extra_in_cache ({len(cmp_data['extra_in_cache'])}): {cmp_data['extra_in_cache'][:5]}", file=sys.stderr)
            if cmp_data["content_mismatches"]:
                print(f"  content_mismatches ({len(cmp_data['content_mismatches'])}): {json.dumps(cmp_data['content_mismatches'][:3], indent=2)}", file=sys.stderr)
            failed = True
    if cleanup_errors:
        failed = True

    if failed:
        sys.exit(1)
    print("\nPASS: address book and calendar factories recovered cleanly from all SIGKILL rounds.")


if __name__ == "__main__":
    main()
PYEOF
