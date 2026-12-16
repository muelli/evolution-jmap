#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Headless soak test for the JMAP address book and calendar EDS backends.
#
# Creates a dedicated throwaway account on a Stalwart server, pre-seeds
# contacts and recurring calendar events, runs both evolution-addressbook-factory
# and evolution-calendar-factory in a private D-Bus session against that account
# while soak-load.py continuously mutates contacts and events, samples crashes,
# RSS, open file descriptors, thread counts, cache size, and sync state on a
# fixed interval (default: every 10 minutes for 24 hours), and verifies final
# SQLite integrity plus cache vs. server UID and content hash equality.
#
# The backend shared libraries are copied into OUTPUT_DIR/modules/ at start so
# concurrent rebuilds in the repository cannot disturb a long-running soak.
# The throwaway account, its linked DKIM keys, and its domain are always removed
# on normal exit or SIGTERM.
#
# Environment variables:
#   SOAK_LOAD_PY             Path to soak-load.py (default: ci/soak-load.py)
#   DURATION                 Soak duration e.g. 24h, 30m, 90s (default: 24h)
#   SAMPLE_INTERVAL          Seconds between samples (default: 600)
#   RATE                     soak-load.py mutation rate in ops/s (default: 0.25)
#   SEED                     Deterministic PRNG seed (default: 20261201)
#   PRE_SEED_CONTACTS        Initial contacts seeded before soak (default: 50)
#   PRE_SEED_EVENTS          Initial recurring events seeded (default: 50)
#   STALL_MS                 Main-loop stall watchdog limit in ms (default: 1000; 0 disables)
#   OUTPUT_DIR               Directory for logs, samples.jsonl, status.json, report.json
#   STALWART_URL             Stalwart JMAP base URL (or ~/.config/evolution-jmap/stalwart-creds)
#   STALWART_USER            Stalwart admin username (default: admin)
#   STALWART_PASSWORD        Stalwart admin password
#   BOOK_MODULE              Path to libjmap_backend_book_module.so (auto-detected)
#   CAL_MODULE               Path to libjmap_backend_cal_module.so (auto-detected)
#   KEEP_SCRATCH             Set to 1 to preserve private XDG runtime/cache dir on exit
#   MAX_RSS_SLOPE_KB_PER_HR  Steady-state RSS growth alert threshold in kB/h (default: 2048)
#   MAX_FD_SLOPE_PER_HR      Steady-state FD growth alert threshold in fds/h (default: 1.0)
#   MAX_FD_NET_GROWTH        Steady-state net FD increase alert threshold (default: 20)
#
# Usage:
#   ci/soak-book-cal.sh               Run the soak with current environment settings
#   ci/soak-book-cal.sh --self-test   Run offline unit tests for helper logic

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if [ "${1:-}" = "--self-test" ]; then
    export SOAK_SELF_TEST=1
else
    export SOAK_SELF_TEST=0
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

    export SOAK_LOAD_PY BOOK_MODULE CAL_MODULE
fi

export REPO_ROOT
export DURATION="${DURATION:-24h}"
export SAMPLE_INTERVAL="${SAMPLE_INTERVAL:-600}"
export RATE="${RATE:-0.25}"
export SEED="${SEED:-20261201}"
export PRE_SEED_CONTACTS="${PRE_SEED_CONTACTS:-50}"
export PRE_SEED_EVENTS="${PRE_SEED_EVENTS:-50}"
export STALL_MS="${STALL_MS:-1000}"
export KEEP_SCRATCH="${KEEP_SCRATCH:-0}"
export MAX_RSS_SLOPE_KB_PER_HR="${MAX_RSS_SLOPE_KB_PER_HR:-2048}"
export MAX_FD_SLOPE_PER_HR="${MAX_FD_SLOPE_PER_HR:-1.0}"
export MAX_FD_NET_GROWTH="${MAX_FD_NET_GROWTH:-20}"

exec python3 - <<'PYEOF'
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later

import base64
import datetime
import gc
import hashlib
import json
import math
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


def parse_duration(val):
    s = str(val).strip().lower()
    if s.endswith("h"):
        return float(s[:-1]) * 3600.0
    if s.endswith("m"):
        return float(s[:-1]) * 60.0
    if s.endswith("s"):
        return float(s[:-1])
    return float(s)


def load_creds():
    creds = {}
    path = os.path.expanduser("~/.config/evolution-jmap/stalwart-creds")
    if os.path.isfile(path):
        with open(path, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                k, v = line.split("=", 1)
                creds[k.strip()] = v.strip().strip("\"'")
    url = os.environ.get("STALWART_URL") or creds.get("STALWART_URL")
    user = os.environ.get("STALWART_USER") or creds.get("STALWART_USER") or "admin"
    pw = os.environ.get("STALWART_PASSWORD") or creds.get("STALWART_PASSWORD")
    if not url or not pw:
        raise RuntimeError("STALWART_URL and STALWART_PASSWORD must be set or present in ~/.config/evolution-jmap/stalwart-creds")
    return url.rstrip("/"), user, pw


def detect_git_rev(repo_root):
    try:
        out = subprocess.check_output(
            ["git", "-C", repo_root, "rev-parse", "HEAD"],
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
        return out.decode().strip()
    except Exception:
        return "unknown"


class JmapSession:
    def __init__(self, base_url, user, password, timeout=30):
        self.base_url = base_url.rstrip("/")
        self.auth = "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()
        self.timeout = timeout
        sess = self._req(self.base_url + "/.well-known/jmap")
        api = sess["apiUrl"]
        p_base = urllib.parse.urlsplit(self.base_url)
        p_api = urllib.parse.urlsplit(api)
        self.api_url = urllib.parse.urlunsplit((p_base.scheme, p_base.netloc, p_api.path, p_api.query, p_api.fragment))
        self.primary = sess.get("primaryAccounts", {})

    def _req(self, url, body=None):
        data = None if body is None else json.dumps(body).encode("utf-8")
        headers = {
            "Authorization": self.auth,
            "Content-Type": "application/json",
            "Accept": "application/json",
        }
        req = urllib.request.Request(url, data=data, headers=headers)
        with urllib.request.urlopen(req, timeout=self.timeout) as resp:
            raw = resp.read()
            return json.loads(raw) if raw else {}

    def call(self, using, method_calls):
        caps = list(dict.fromkeys([CORE] + list(using)))
        calls = [[name, args, f"c{i}"] for i, (name, args) in enumerate(method_calls)]
        resp = self._req(self.api_url, {"using": caps, "methodCalls": calls})
        return resp.get("methodResponses", [])


class TcpRelay:
    """Loopback TCP relay to Stalwart without idle timeouts (preserves long-lived push streams)."""

    def __init__(self, target_host, target_port):
        self.target_host = target_host
        self.target_port = target_port
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        self.sock.listen(128)
        self.sock.settimeout(0.5)
        self.stop_event = threading.Event()
        self.lock = threading.Lock()
        self.active_sockets = set()
        self.total_conns = 0
        self.thread = threading.Thread(target=self._accept_loop, daemon=True)
        self.thread.start()

    def _register(self, s):
        with self.lock:
            self.active_sockets.add(s)

    def _unregister(self, s):
        with self.lock:
            self.active_sockets.discard(s)

    def _accept_loop(self):
        while not self.stop_event.is_set():
            try:
                client_sock, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with self.lock:
                self.total_conns += 1
            t = threading.Thread(target=self._handle, args=(client_sock,), daemon=True)
            t.start()

    def _handle(self, client_sock):
        try:
            upstream = socket.create_connection((self.target_host, self.target_port), timeout=15)
        except OSError:
            client_sock.close()
            return

        # Critical for long-lived WebSocket / EventSource push connections:
        # remove the connect timeout so quiet streams stay open indefinitely.
        client_sock.settimeout(None)
        upstream.settimeout(None)
        for s in (client_sock, upstream):
            try:
                s.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)
            except OSError:
                pass
            self._register(s)

        def pump(src, dst):
            try:
                while not self.stop_event.is_set():
                    data = src.recv(16384)
                    if not data:
                        break
                    dst.sendall(data)
            except OSError:
                pass
            finally:
                try:
                    dst.shutdown(socket.SHUT_WR)
                except OSError:
                    pass

        t1 = threading.Thread(target=pump, args=(client_sock, upstream), daemon=True)
        t2 = threading.Thread(target=pump, args=(upstream, client_sock), daemon=True)
        t1.start()
        t2.start()
        t1.join()
        t2.join()
        for s in (client_sock, upstream):
            self._unregister(s)
            try:
                s.close()
            except OSError:
                pass

    def close(self):
        self.stop_event.set()
        try:
            self.sock.close()
        except OSError:
            pass
        with self.lock:
            socks = list(self.active_sockets)
        for s in socks:
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                s.close()
            except OSError:
                pass


def create_temp_account(base_url, admin_user, admin_pw):
    admin = JmapSession(base_url, admin_user, admin_pw)
    acc = admin.primary[ADMIN]
    stamp = f"{int(time.time())}-{os.getpid()}"
    domain_name = f"agy-soak-{stamp}.test"
    local_part = "soak"
    email = f"{local_part}@{domain_name}"
    user_pw = secrets.token_urlsafe(18)

    res = admin.call([ADMIN], [("x:Domain/set", {"accountId": acc, "create": {"d": {"name": domain_name, "enable": True}}})])
    domain_id = res[0][1]["created"]["d"]["id"]

    res = admin.call([ADMIN], [("x:Account/set", {"accountId": acc, "create": {"u": {"@type": "User", "name": local_part, "domainId": domain_id}}})])
    account_id = res[0][1]["created"]["u"]["id"]

    admin.call([ADMIN], [("x:Account/set", {"accountId": acc, "update": {account_id: {"credentials": {"0": {"@type": "Password", "secret": user_pw}}}}})])
    return admin, acc, domain_id, account_id, domain_name, email, user_pw


def cleanup_temp_account(admin, admin_acc, domain_id, account_id):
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

    if books:
        book_id = books[0]["id"]
    else:
        r = client.call([CONTACTS], [("AddressBook/set", {"accountId": acc_contacts, "create": {"b": {"name": "Contacts", "isDefault": True}}})])
        book_id = r[0][1]["created"]["b"]["id"]

    if cals:
        cal_id = cals[0]["id"]
    else:
        r = client.call([CALENDARS], [("Calendar/set", {"accountId": acc_calendars, "create": {"c": {"name": "Calendar", "isDefault": True}}})])
        cal_id = r[0][1]["created"]["c"]["id"]

    batch_size = 50
    for start in range(0, n_contacts, batch_size):
        create = {}
        for i in range(start, min(n_contacts, start + batch_size)):
            fn = rng.choice(FIRST_NAMES)
            ln = rng.choice(LAST_NAMES)
            create[f"c{i}"] = {
                "addressBookIds": {book_id: True},
                "kind": "individual",
                "name": {
                    "full": f"{fn} {ln} Seed-{i:04d}",
                    "components": [
                        {"kind": "given", "value": fn},
                        {"kind": "surname", "value": ln},
                    ],
                },
                "emails": {"e0": {"address": f"{fn.lower()}.{ln.lower()}.{i}@seed.example"}},
                "phones": {"p0": {"number": f"+1-555-{i:04d}"}},
            }
        resp = client.call([CONTACTS], [("ContactCard/set", {"accountId": acc_contacts, "create": create})])[0][1]
        if resp.get("notCreated"):
            raise RuntimeError(f"pre-seed contacts failed: {resp['notCreated']}")

    base_day = datetime.datetime(2026, 6, 1, 9, 0, 0)
    freqs = ["daily", "weekly", "monthly"]
    for start in range(0, n_events, batch_size):
        create = {}
        for i in range(start, min(n_events, start + batch_size)):
            dt = base_day + datetime.timedelta(days=i % 28, hours=(i % 8))
            start_iso = dt.strftime("%Y-%m-%dT%H:%M:%S")
            ev = {
                "calendarIds": {cal_id: True},
                "title": f"Seed Recurring Event {i:04d}",
                "start": start_iso,
                "timeZone": "UTC",
                "duration": "PT1H",
                "recurrenceRule": {
                    "@type": "RecurrenceRule",
                    "frequency": freqs[i % len(freqs)],
                    "count": 6,
                },
            }
            if i % 5 == 0:
                ov_dt = dt + datetime.timedelta(days=1 if freqs[i % len(freqs)] == "daily" else 7)
                ov_key = ov_dt.strftime("%Y-%m-%dT%H:%M:%S")
                ev["recurrenceOverrides"] = {
                    ov_key: {"title": f"Seed Override Event {i:04d}", "duration": "PT2H"}
                }
            create[f"e{i}"] = ev
        resp = client.call([CALENDARS], [("CalendarEvent/set", {"accountId": acc_calendars, "create": create})])[0][1]
        if resp.get("notCreated"):
            raise RuntimeError(f"pre-seed events failed: {resp['notCreated']}")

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


def paginated_fetch_all(client, cap, obj_type, account_id, page_size=500, get_chunk=250):
    """Fetch all objects via /query pagination plus chunked /get calls so large accounts never hit maxObjectsInGet."""
    all_ids = []
    position = 0
    query_state = None
    while True:
        r = client.call(
            [cap],
            [(f"{obj_type}/query", {"accountId": account_id, "position": position, "limit": page_size})],
        )[0][1]
        query_state = r.get("queryState", query_state)
        ids = r.get("ids", [])
        all_ids.extend(ids)
        if len(ids) < page_size:
            break
        position += len(ids)

    seen = set()
    unique_ids = []
    for oid in all_ids:
        if oid not in seen:
            seen.add(oid)
            unique_ids.append(oid)

    items = []
    state = None
    if not unique_ids:
        r = client.call([cap], [(f"{obj_type}/get", {"accountId": account_id, "ids": []})])[0][1]
        state = r.get("state")
        return state, items

    for i in range(0, len(unique_ids), get_chunk):
        chunk = unique_ids[i:i + get_chunk]
        r = client.call([cap], [(f"{obj_type}/get", {"accountId": account_id, "ids": chunk})])[0][1]
        state = r.get("state", state)
        items.extend(r.get("list", []))
    return state, items


def fetch_server_contacts(base_url, email, password, book_id):
    client = JmapSession(base_url, email, password)
    acc = client.primary[CONTACTS]
    state, all_cards = paginated_fetch_all(client, CONTACTS, "ContactCard", acc)
    cards = [c for c in all_cards if (c.get("addressBookIds") or {}).get(book_id) is True]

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
    state, all_events = paginated_fetch_all(client, CALENDARS, "CalendarEvent", acc)
    events = [ev for ev in all_events if (ev.get("calendarIds") or {}).get(cal_id) is True]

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
                "server": server_map[uid]["data"],
                "cache": cache_map[uid]["data"],
            })
    return {
        "server_count": len(server_map),
        "cache_count": len(cache_map),
        "missing_in_cache": missing,
        "extra_in_cache": extra,
        "content_mismatches": content_diffs,
        "server_manifest_hash": compute_manifest_hash(server_map),
        "cache_manifest_hash": compute_manifest_hash(cache_map),
        "exact_match": (not missing and not extra and not content_diffs),
    }


def linear_slope(xs, ys):
    """Ordinary least squares slope of y per unit of x."""
    n = len(xs)
    if n < 2:
        return 0.0
    mx = sum(xs) / n
    my = sum(ys) / n
    denom = sum((x - mx) ** 2 for x in xs)
    if denom <= 0.0:
        return 0.0
    numer = sum((x - mx) * (y - my) for x, y in zip(xs, ys))
    return numer / denom


def summarize_series(samples, kind, warmup_sec):
    """Compute steady-state RSS, HWM, FD, thread, and cache statistics for one factory."""
    if not samples:
        return {"sample_count": 0}

    all_t_hrs = [s["elapsed_sec"] / 3600.0 for s in samples]
    all_rss = [s[kind]["total_vm_rss_kb"] for s in samples]
    all_hwm = [s[kind]["total_vm_hwm_kb"] for s in samples]
    all_fds = [s[kind]["total_fd_count"] for s in samples]
    all_threads = [s[kind]["total_threads"] for s in samples]
    all_db_bytes = [s[kind]["cache"].get("bytes") or 0 for s in samples]
    sync_tags = [s[kind]["cache"].get("sync_tag") for s in samples if s[kind]["cache"].get("sync_tag")]

    steady = [s for s in samples if s["elapsed_sec"] >= warmup_sec]
    if len(steady) < 2:
        steady = samples

    st_hrs = [s["elapsed_sec"] / 3600.0 for s in steady]
    st_rss = [s[kind]["total_vm_rss_kb"] for s in steady]
    st_fds = [s[kind]["total_fd_count"] for s in steady]

    rss_slope = linear_slope(st_hrs, st_rss)
    fd_slope = linear_slope(st_hrs, st_fds)
    fd_net = st_fds[-1] - st_fds[0] if len(st_fds) >= 2 else 0
    rss_net = st_rss[-1] - st_rss[0] if len(st_rss) >= 2 else 0

    def percentile(vals, p):
        s_vals = sorted(vals)
        idx = min(len(s_vals) - 1, max(0, int(math.ceil(p * len(s_vals))) - 1))
        return s_vals[idx]

    return {
        "sample_count": len(samples),
        "steady_sample_count": len(steady),
        "span_hours": round(all_t_hrs[-1] - all_t_hrs[0], 4),
        "steady_span_hours": round(st_hrs[-1] - st_hrs[0], 4),
        "vm_rss_kb": {
            "initial": all_rss[0],
            "steady_initial": st_rss[0],
            "min": min(all_rss),
            "median": percentile(all_rss, 0.50),
            "p95": percentile(all_rss, 0.95),
            "max": max(all_rss),
            "final": all_rss[-1],
            "steady_net_kb": rss_net,
            "steady_slope_kb_per_hr": round(rss_slope, 2),
        },
        "vm_hwm_kb": {
            "initial": all_hwm[0],
            "max": max(all_hwm),
            "final": all_hwm[-1],
        },
        "fd_count": {
            "initial": all_fds[0],
            "steady_initial": st_fds[0],
            "min": min(all_fds),
            "median": percentile(all_fds, 0.50),
            "p95": percentile(all_fds, 0.95),
            "max": max(all_fds),
            "final": all_fds[-1],
            "steady_net": fd_net,
            "steady_slope_per_hr": round(fd_slope, 3),
        },
        "threads": {
            "min": min(all_threads),
            "max": max(all_threads),
            "final": all_threads[-1],
        },
        "cache_db_bytes": {
            "initial": all_db_bytes[0],
            "max": max(all_db_bytes),
            "final": all_db_bytes[-1],
        },
        "distinct_sync_tags": len(set(sync_tags)),
        "last_sync_tag": sync_tags[-1] if sync_tags else None,
        "last_view_events": samples[-1][kind].get("view_events", {}),
    }


SESSION_DRIVER_CODE = r'''
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later

import gc
import hashlib
import json
import os
import re
import shutil
import signal
import sqlite3
import subprocess
import sys
import time

import gi
gi.require_version("GLib", "2.0")
gi.require_version("EDataServer", "1.2")
gi.require_version("EBook", "1.2")
gi.require_version("EBookContacts", "1.2")
gi.require_version("ECal", "2.0")
from gi.repository import EBook, EBookContacts, ECal, EDataServer, GLib

CFG_PATH = sys.argv[1]
OUT_PATH = sys.argv[2]

with open(CFG_PATH, encoding="utf-8") as f:
    CFG = json.load(f)

BOOK_UID = CFG["book_source_uid"]
CAL_UID = CFG["cal_source_uid"]
PASSWORD = CFG["password"]
DURATION = float(CFG["duration_sec"])
SAMPLE_INTERVAL = max(1.0, float(CFG["sample_interval_sec"]))
RATE = float(CFG["rate"])
SEED = int(CFG["seed"])
OUTPUT_DIR = CFG["output_dir"]
SAMPLES_PATH = os.path.join(OUTPUT_DIR, "samples.jsonl")
STATUS_PATH = os.path.join(OUTPUT_DIR, "status.json")
SOAK_LOG_PATH = os.path.join(OUTPUT_DIR, "soak-load.jsonl")
SOAK_STDERR_PATH = os.path.join(OUTPUT_DIR, "soak-load.stderr")
BOOK_LOG_PATH = os.path.join(OUTPUT_DIR, "book-factory.log")
CAL_LOG_PATH = os.path.join(OUTPUT_DIR, "cal-factory.log")
REGISTRY_LOG_PATH = os.path.join(OUTPUT_DIR, "registry.log")
XDG_RUNTIME_DIR = os.environ["XDG_RUNTIME_DIR"]
XDG_CACHE_HOME = os.environ["XDG_CACHE_HOME"]


def find_session_pids(needle):
    out = []
    marker = f"XDG_RUNTIME_DIR={XDG_RUNTIME_DIR}".encode()
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        pid = int(entry)
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as f:
                cmd = f.read().replace(b"\x00", b" ").decode("utf-8", errors="ignore").strip()
            if needle not in cmd:
                continue
            with open(f"/proc/{pid}/environ", "rb") as f:
                env = f.read()
            if marker in env:
                out.append((pid, cmd))
        except OSError:
            continue
    out.sort(key=lambda x: x[0])
    return out


def sample_pid_proc(pid, cmd):
    info = {
        "pid": pid,
        "cmd": cmd.split()[0] if cmd else "",
        "vm_rss_kb": 0,
        "vm_hwm_kb": 0,
        "vm_size_kb": 0,
        "threads": 0,
        "fd_count": 0,
        "fd_types": {"socket": 0, "anon_inode": 0, "pipe": 0, "file": 0, "other": 0},
    }
    try:
        with open(f"/proc/{pid}/status", encoding="utf-8", errors="ignore") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    info["vm_rss_kb"] = int(line.split()[1])
                elif line.startswith("VmHWM:"):
                    info["vm_hwm_kb"] = int(line.split()[1])
                elif line.startswith("VmSize:"):
                    info["vm_size_kb"] = int(line.split()[1])
                elif line.startswith("Threads:"):
                    info["threads"] = int(line.split()[1])
    except OSError:
        return None

    try:
        fds = os.listdir(f"/proc/{pid}/fd")
        info["fd_count"] = len(fds)
        for fd in fds:
            try:
                target = os.readlink(f"/proc/{pid}/fd/{fd}")
                if target.startswith("socket:"):
                    info["fd_types"]["socket"] += 1
                elif target.startswith("anon_inode:"):
                    info["fd_types"]["anon_inode"] += 1
                elif target.startswith("pipe:"):
                    info["fd_types"]["pipe"] += 1
                elif target.startswith("/"):
                    info["fd_types"]["file"] += 1
                else:
                    info["fd_types"]["other"] += 1
            except OSError:
                info["fd_types"]["other"] += 1
    except OSError:
        pass
    return info


def find_cache_db(kind, uid):
    sub = "addressbook" if kind == "book" else "calendar"
    direct = os.path.join(XDG_CACHE_HOME, "evolution", sub, uid, "cache.db")
    if os.path.isfile(direct):
        return direct
    root = os.path.join(XDG_CACHE_HOME, "evolution", sub)
    if os.path.isdir(root):
        for dirpath, _, filenames in os.walk(root):
            if "cache.db" in filenames:
                return os.path.join(dirpath, "cache.db")
    return None


def inspect_cache_db(path, kind, check_integrity=False):
    if not path or not os.path.isfile(path):
        return {"exists": False, "path": path, "bytes": 0, "sync_tag": None, "object_count": 0}
    res = {
        "exists": True,
        "path": path,
        "bytes": os.path.getsize(path),
        "wal_bytes": os.path.getsize(path + "-wal") if os.path.isfile(path + "-wal") else 0,
        "journal_exists": os.path.isfile(path + "-journal"),
        "sync_tag": None,
        "object_count": 0,
    }
    try:
        uri = f"file:{path}?mode=ro"
        conn = sqlite3.connect(uri, uri=True, timeout=5.0)
        try:
            conn.execute("PRAGMA busy_timeout = 5000")
            if check_integrity:
                res["integrity"] = [row[0] for row in conn.execute("PRAGMA integrity_check").fetchall()]
            tables = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
            if "ECacheKeys" in tables:
                key_name = "user::ebmb::sync-tag" if kind == "book" else "user::ecmb::sync-tag"
                row = conn.execute("SELECT value FROM ECacheKeys WHERE key=?", (key_name,)).fetchone()
                if row:
                    res["sync_tag"] = row[0]
            if "ECacheObjects" in tables:
                row = conn.execute("SELECT COUNT(*) FROM ECacheObjects").fetchone()
                if row:
                    res["object_count"] = int(row[0])
        finally:
            conn.close()
    except Exception as e:
        res["read_error"] = str(e)
    return res


def read_factory_log_lines(path, pids=(), since_epoch=None):
    lines = []
    if path and os.path.isfile(path):
        try:
            with open(path, encoding="utf-8", errors="ignore") as f:
                lines.extend(f.read().splitlines())
        except OSError:
            pass
    if pids and shutil.which("journalctl"):
        cmd = ["journalctl", "--user", "--no-pager", "-o", "cat"]
        if since_epoch is not None:
            cmd.extend(["--since", f"@{int(since_epoch)}"])
        for pid in sorted(set(pids)):
            cmd.append(f"_PID={int(pid)}")
        try:
            proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, timeout=10)
            if proc.returncode == 0 and proc.stdout:
                lines.extend(proc.stdout.splitlines())
        except Exception:
            pass
    return lines


def count_stalls_in_lines(lines):
    return sum(1 for line in lines if "main loop blocked for at least" in line)


def watchdog_armed_in_lines(lines):
    return any("stall watchdog on:" in line for line in lines)


def count_stalls_in_log(path, pids=(), since_epoch=None):
    return count_stalls_in_lines(read_factory_log_lines(path, pids, since_epoch))


def watchdog_armed_in_log(path, pids=(), since_epoch=None):
    return watchdog_armed_in_lines(read_factory_log_lines(path, pids, since_epoch))


class IncrementalSoakLogReader:
    def __init__(self, path):
        self.path = path
        self.offset = 0
        self.counts = {}
        self.total_changes = 0
        self.summary = None

    def poll(self):
        if not os.path.isfile(self.path):
            return self.counts
        try:
            with open(self.path, "r", encoding="utf-8", errors="ignore") as f:
                f.seek(self.offset)
                while True:
                    pos = f.tell()
                    line = f.readline()
                    if not line:
                        break
                    if not line.endswith("\n"):
                        f.seek(pos)
                        break
                    self.offset = f.tell()
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        rec = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if rec.get("type") == "summary":
                        self.summary = rec
                    elif "action" in rec:
                        act = rec["action"]
                        self.counts[act] = self.counts.get(act, 0) + 1
                        self.total_changes += 1
        except OSError:
            pass
        return self.counts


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


def wait_connected(src, timeout=25.0):
    ctx = GLib.MainContext.default()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if src.get_connection_status() == EDataServer.SourceConnectionStatus.CONNECTED:
            return True
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.02)
    return src.get_connection_status() == EDataServer.SourceConnectionStatus.CONNECTED


def dump_book_items(client):
    ok, contacts = client.get_contacts_sync("#t", None)
    if not ok:
        raise RuntimeError("get_contacts_sync returned False")
    fmt30 = getattr(EBookContacts.VCardFormat, "30")
    items = {}
    for c in contacts:
        uid, entry = parse_vcard_canonical(c.to_string(fmt30))
        items[uid] = entry
    return items


def dump_cal_items(client):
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
    return items


def main():
    kr = subprocess.run(
        ["gnome-keyring-daemon", "--daemonize", "--unlock", "--components=secrets"],
        input=b"\n",
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if kr.returncode != 0:
        raise RuntimeError(f"gnome-keyring-daemon unlock failed: {kr.stderr.decode()}")

    reg_log = open(REGISTRY_LOG_PATH, "w", encoding="utf-8")
    book_log = open(BOOK_LOG_PATH, "w", encoding="utf-8")
    cal_log = open(CAL_LOG_PATH, "w", encoding="utf-8")
    soak_stderr = open(SOAK_STDERR_PATH, "w", encoding="utf-8")
    samples_fp = open(SAMPLES_PATH, "w", encoding="utf-8")

    reg_proc = None
    book_proc = None
    cal_proc = None
    soak_proc = None
    session_start_epoch = int(time.time()) - 1
    seen_pids = {"book": set(), "cal": set()}

    def start_factory(kind):
        if kind == "book":
            p = subprocess.Popen(
                ["/usr/libexec/evolution-addressbook-factory", "-r"],
                stdout=book_log,
                stderr=book_log,
            )
        else:
            p = subprocess.Popen(
                ["/usr/libexec/evolution-calendar-factory", "-r"],
                stdout=cal_log,
                stderr=cal_log,
            )
        seen_pids[kind].add(p.pid)
        return p

    try:
        reg_proc = subprocess.Popen(
            ["/usr/libexec/evolution-source-registry"],
            stdout=reg_log,
            stderr=reg_log,
        )
        time.sleep(1.0)

        reg = EDataServer.SourceRegistry.new_sync(None)
        book_src = reg.ref_source(BOOK_UID)
        cal_src = reg.ref_source(CAL_UID)
        if book_src is None or cal_src is None:
            raise RuntimeError("configured sources not found in registry")
        book_src.store_password_sync(PASSWORD, True, None)
        cal_src.store_password_sync(PASSWORD, True, None)

        book_proc = start_factory("book")
        cal_proc = start_factory("cal")
        time.sleep(1.0)

        view_counts = {
            "book": {"added": 0, "modified": 0, "removed": 0, "view_active": False},
            "cal": {"added": 0, "modified": 0, "removed": 0, "view_active": False},
        }
        clients = {"book": None, "cal": None}
        views = {"book": None, "cal": None}

        def connect_kind(kind):
            if kind == "book":
                client = EBook.BookClient.connect_sync(book_src, 0xFFFFFFFF, None)
                if not wait_connected(book_src, timeout=30.0):
                    raise RuntimeError(f"book source failed to connect: {book_src.get_connection_status()}")
                client.refresh_sync(None)
                clients["book"] = client
                try:
                    ok, view = client.get_view_sync("#t", None)
                    if ok and view is not None:
                        view.connect("objects-added", lambda _v, _objs: view_counts["book"].__setitem__("added", view_counts["book"]["added"] + 1))
                        view.connect("objects-modified", lambda _v, _objs: view_counts["book"].__setitem__("modified", view_counts["book"]["modified"] + 1))
                        view.connect("objects-removed", lambda _v, _objs: view_counts["book"].__setitem__("removed", view_counts["book"]["removed"] + 1))
                        view.start()
                        views["book"] = view
                        view_counts["book"]["view_active"] = True
                except Exception as e:
                    print(f"[warn] book view setup skipped: {e}", file=sys.stderr, flush=True)
            else:
                client = ECal.Client.connect_sync(cal_src, ECal.ClientSourceType.EVENTS, 0xFFFFFFFF, None)
                if not wait_connected(cal_src, timeout=30.0):
                    raise RuntimeError(f"cal source failed to connect: {cal_src.get_connection_status()}")
                client.refresh_sync(None)
                clients["cal"] = client
                try:
                    ok, view = client.get_view_sync("#t", None)
                    if ok and view is not None:
                        view.connect("objects-added", lambda _v, _objs: view_counts["cal"].__setitem__("added", view_counts["cal"]["added"] + 1))
                        view.connect("objects-modified", lambda _v, _objs: view_counts["cal"].__setitem__("modified", view_counts["cal"]["modified"] + 1))
                        view.connect("objects-removed", lambda _v, _objs: view_counts["cal"].__setitem__("removed", view_counts["cal"]["removed"] + 1))
                        view.start()
                        views["cal"] = view
                        view_counts["cal"]["view_active"] = True
                except Exception as e:
                    print(f"[warn] cal view setup skipped: {e}", file=sys.stderr, flush=True)

        connect_kind("book")
        connect_kind("cal")

        known_pids = {
            "book": {pid for pid, _ in find_session_pids("evolution-addressbook-factory")},
            "cal": {pid for pid, _ in find_session_pids("evolution-calendar-factory")},
        }
        crashes = {"book": [], "cal": []}
        soak_restarts = []

        soak_cmd = [
            sys.executable,
            CFG["soak_load_py"],
            "--url", CFG["stalwart_url"],
            "--user", CFG["user"],
            "--password", PASSWORD,
            "--rate", str(RATE),
            "--duration", str(int(DURATION) + 30),
            "--seed", str(SEED),
            "--log", SOAK_LOG_PATH,
        ]
        soak_proc = subprocess.Popen(soak_cmd, stdout=subprocess.PIPE, stderr=soak_stderr)
        log_reader = IncrementalSoakLogReader(SOAK_LOG_PATH)

        start_mono = time.monotonic()
        end_mono = start_mono + DURATION
        next_sample_mono = start_mono
        stop_requested = False

        def handle_stop(signum, _frame):
            nonlocal stop_requested
            stop_requested = True

        signal.signal(signal.SIGTERM, handle_stop)
        signal.signal(signal.SIGINT, handle_stop)

        def collect_factory_sample(kind):
            needle = "evolution-addressbook-factory" if kind == "book" else "evolution-calendar-factory"
            uid = BOOK_UID if kind == "book" else CAL_UID
            log_path = BOOK_LOG_PATH if kind == "book" else CAL_LOG_PATH
            procs = []
            tot_rss = 0
            tot_hwm = 0
            tot_size = 0
            tot_threads = 0
            tot_fds = 0
            tot_fd_types = {"socket": 0, "anon_inode": 0, "pipe": 0, "file": 0, "other": 0}
            for pid, cmd in find_session_pids(needle):
                seen_pids[kind].add(pid)
                s = sample_pid_proc(pid, cmd)
                if s is None:
                    continue
                procs.append(s)
                tot_rss += s["vm_rss_kb"]
                tot_hwm += s["vm_hwm_kb"]
                tot_size += s["vm_size_kb"]
                tot_threads += s["threads"]
                tot_fds += s["fd_count"]
                for k, v in s["fd_types"].items():
                    tot_fd_types[k] += v
            db_path = find_cache_db(kind, uid)
            cache = inspect_cache_db(db_path, kind, check_integrity=False)
            return {
                "alive": len(procs) > 0,
                "pids": [p["pid"] for p in procs],
                "procs": procs,
                "crash_count": len(crashes[kind]),
                "total_vm_rss_kb": tot_rss,
                "total_vm_hwm_kb": tot_hwm,
                "total_vm_size_kb": tot_size,
                "total_threads": tot_threads,
                "total_fd_count": tot_fds,
                "total_fd_types": tot_fd_types,
                "cache": cache,
                "view_events": dict(view_counts[kind]),
                "stall_warnings": count_stalls_in_log(log_path, seen_pids[kind], session_start_epoch),
            }

        sample_idx = 0

        def take_sample():
            nonlocal sample_idx
            elapsed = round(time.monotonic() - start_mono, 2)
            soak_counts = dict(log_reader.poll())
            rec = {
                "sample": sample_idx,
                "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                "elapsed_sec": elapsed,
                "book": collect_factory_sample("book"),
                "cal": collect_factory_sample("cal"),
                "soak_load": {
                    "alive": soak_proc.poll() is None,
                    "total_changes": log_reader.total_changes,
                    "actions": soak_counts,
                },
            }
            samples_fp.write(json.dumps(rec) + "\n")
            samples_fp.flush()

            tmp_status = STATUS_PATH + ".tmp"
            with open(tmp_status, "w", encoding="utf-8") as sf:
                json.dump({
                    "state": "running",
                    "started_utc": CFG["started_utc"],
                    "duration_sec": DURATION,
                    "latest_sample": rec,
                }, sf, indent=2)
            os.replace(tmp_status, STATUS_PATH)

            print(
                f"[sample {sample_idx:03d} t={elapsed:7.1f}s] "
                f"book: rss={rec['book']['total_vm_rss_kb']}kB fd={rec['book']['total_fd_count']} "
                f"obj={rec['book']['cache']['object_count']} tag={rec['book']['cache']['sync_tag']} "
                f"crashes={rec['book']['crash_count']} stalls={rec['book']['stall_warnings']} | "
                f"cal: rss={rec['cal']['total_vm_rss_kb']}kB fd={rec['cal']['total_fd_count']} "
                f"obj={rec['cal']['cache']['object_count']} tag={rec['cal']['cache']['sync_tag']} "
                f"crashes={rec['cal']['crash_count']} stalls={rec['cal']['stall_warnings']} | "
                f"ops={log_reader.total_changes}",
                flush=True,
            )
            sample_idx += 1

        ctx = GLib.MainContext.default()
        last_watch_mono = start_mono

        # Main soak loop: pump GLib main context smoothly while checking crashes every 1s and sampling every SAMPLE_INTERVAL.
        while not stop_requested and time.monotonic() < end_mono:
            while ctx.pending():
                ctx.iteration(False)

            now = time.monotonic()
            if now >= next_sample_mono:
                take_sample()
                while next_sample_mono <= now:
                    next_sample_mono += SAMPLE_INTERVAL

            if now - last_watch_mono >= 1.0:
                last_watch_mono = now
                for kind, proc_ref_name, needle in (
                    ("book", "book_proc", "evolution-addressbook-factory"),
                    ("cal", "cal_proc", "evolution-calendar-factory"),
                ):
                    proc_obj = book_proc if kind == "book" else cal_proc
                    cur_pids = {pid for pid, _ in find_session_pids(needle)}
                    gone = sorted(known_pids[kind] - cur_pids)
                    proc_rc = proc_obj.poll()
                    if proc_rc is not None or gone:
                        ev = {
                            "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                            "elapsed_sec": round(now - start_mono, 2),
                            "factory_exit_code": proc_rc,
                            "disappeared_pids": gone,
                            "remaining_pids": sorted(cur_pids),
                        }
                        crashes[kind].append(ev)
                        print(f"[CRASH] {kind} factory crash detected: {ev}", file=sys.stderr, flush=True)
                        if proc_rc is not None:
                            new_p = start_factory(kind)
                            if kind == "book":
                                book_proc = new_p
                            else:
                                cal_proc = new_p
                            time.sleep(1.0)
                        try:
                            connect_kind(kind)
                        except Exception as ce:
                            print(f"[warn] reconnect after {kind} crash failed: {ce}", file=sys.stderr, flush=True)
                        known_pids[kind] = {pid for pid, _ in find_session_pids(needle)}
                    else:
                        known_pids[kind] |= cur_pids

                if soak_proc.poll() is not None and now + 5.0 < end_mono:
                    rc = soak_proc.returncode
                    soak_restarts.append({
                        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                        "elapsed_sec": round(now - start_mono, 2),
                        "exit_code": rc,
                    })
                    print(f"[warn] soak-load.py exited early with {rc}, restarting", file=sys.stderr, flush=True)
                    rem = max(5, int(end_mono - now) + 15)
                    soak_proc = subprocess.Popen(
                        [
                            sys.executable, CFG["soak_load_py"],
                            "--url", CFG["stalwart_url"],
                            "--user", CFG["user"],
                            "--password", PASSWORD,
                            "--rate", str(RATE),
                            "--duration", str(rem),
                            "--seed", str(SEED + len(soak_restarts)),
                            "--log", SOAK_LOG_PATH,
                        ],
                        stdout=subprocess.PIPE,
                        stderr=soak_stderr,
                    )

            time.sleep(0.05)

        # Stop load generator cleanly before final comparison.
        if soak_proc is not None and soak_proc.poll() is None:
            soak_proc.terminate()
            try:
                soak_proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                soak_proc.kill()
                soak_proc.wait(timeout=5)
        log_reader.poll()

        # Pump GLib loop briefly so pending push notifications settle before recording pre-refresh tags.
        settle_deadline = time.monotonic() + 10.0
        while time.monotonic() < settle_deadline:
            while ctx.pending():
                ctx.iteration(False)
            time.sleep(0.05)

        take_sample()

        pre_refresh_book_tag = inspect_cache_db(find_cache_db("book", BOOK_UID), "book").get("sync_tag")
        pre_refresh_cal_tag = inspect_cache_db(find_cache_db("cal", CAL_UID), "cal").get("sync_tag")

        # Final explicit refresh and canonical cache dump.
        clients["book"].refresh_sync(None)
        clients["cal"].refresh_sync(None)
        book_items = dump_book_items(clients["book"])
        cal_items = dump_cal_items(clients["cal"])

        for k in ("book", "cal"):
            if views[k] is not None:
                try:
                    views[k].stop()
                except Exception:
                    pass
                views[k] = None
            clients[k] = None
        gc.collect()
        close_deadline = time.monotonic() + 0.3
        while time.monotonic() < close_deadline:
            while ctx.pending():
                ctx.iteration(False)
            time.sleep(0.02)

        # Stop factories cleanly before SQLite integrity_check.
        for proc in (book_proc, cal_proc):
            if proc is not None and proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)

        book_db_final = inspect_cache_db(find_cache_db("book", BOOK_UID), "book", check_integrity=True)
        cal_db_final = inspect_cache_db(find_cache_db("cal", CAL_UID), "cal", check_integrity=True)

        result = {
            "stopped_early": stop_requested,
            "elapsed_sec": round(time.monotonic() - start_mono, 2),
            "crashes": crashes,
            "soak_restarts": soak_restarts,
            "soak_summary": log_reader.summary,
            "soak_actions": log_reader.counts,
            "soak_total_changes": log_reader.total_changes,
            "book": {
                "pre_refresh_sync_tag": pre_refresh_book_tag,
                "db_final": book_db_final,
                "stall_warnings": count_stalls_in_log(BOOK_LOG_PATH, seen_pids["book"], session_start_epoch),
                "stall_watchdog_armed": watchdog_armed_in_log(BOOK_LOG_PATH, seen_pids["book"], session_start_epoch),
                "view_events": view_counts["book"],
                "cache_items": book_items,
            },
            "cal": {
                "pre_refresh_sync_tag": pre_refresh_cal_tag,
                "db_final": cal_db_final,
                "stall_warnings": count_stalls_in_log(CAL_LOG_PATH, seen_pids["cal"], session_start_epoch),
                "stall_watchdog_armed": watchdog_armed_in_log(CAL_LOG_PATH, seen_pids["cal"], session_start_epoch),
                "view_events": view_counts["cal"],
                "cache_items": cal_items,
            },
        }
        with open(OUT_PATH, "w", encoding="utf-8") as f:
            json.dump(result, f)
    finally:
        for p in (soak_proc, book_proc, cal_proc, reg_proc):
            if p is not None and p.poll() is None:
                try:
                    p.terminate()
                    p.wait(timeout=5)
                except Exception:
                    try:
                        p.kill()
                    except Exception:
                        pass
        for fp in (samples_fp, soak_stderr, cal_log, book_log, reg_log):
            try:
                fp.close()
            except Exception:
                pass


if __name__ == "__main__":
    main()
'''


def run_self_test():
    # Test duration parser.
    assert parse_duration("24h") == 86400.0
    assert parse_duration("30m") == 1800.0
    assert parse_duration("90s") == 90.0
    assert parse_duration("120") == 120.0

    # Test linear regression slope on flat vs growing series.
    flat = [
        {"elapsed_sec": i * 600, "book": {"total_vm_rss_kb": 40000, "total_vm_hwm_kb": 40500, "total_fd_count": 30, "total_threads": 6, "cache": {"bytes": 102400, "sync_tag": f"s{i}"}}}
        for i in range(10)
    ]
    s_flat = summarize_series(flat, "book", warmup_sec=1800)
    assert abs(s_flat["vm_rss_kb"]["steady_slope_kb_per_hr"]) < 0.01
    assert abs(s_flat["fd_count"]["steady_slope_per_hr"]) < 0.01
    assert s_flat["fd_count"]["steady_net"] == 0
    assert s_flat["distinct_sync_tags"] == 10

    leaking = [
        {"elapsed_sec": i * 3600, "book": {"total_vm_rss_kb": 40000 + i * 5000, "total_vm_hwm_kb": 40000 + i * 5000, "total_fd_count": 30 + i * 4, "total_threads": 6, "cache": {"bytes": 102400, "sync_tag": f"s{i}"}}}
        for i in range(6)
    ]
    s_leak = summarize_series(leaking, "book", warmup_sec=1800)
    assert abs(s_leak["vm_rss_kb"]["steady_slope_kb_per_hr"] - 5000.0) < 0.1
    assert abs(s_leak["fd_count"]["steady_slope_per_hr"] - 4.0) < 0.01
    assert s_leak["fd_count"]["steady_net"] == 16

    # Test paginated_fetch_all across multiple pages and chunks.
    class FakeClient:
        def __init__(self, total):
            self.ids = [f"id-{i}" for i in range(total)]
            self.calls = []

        def call(self, _caps, calls):
            name, args = calls[0]
            self.calls.append((name, args))
            if name.endswith("/query"):
                pos = args["position"]
                lim = args["limit"]
                return [[name, {"queryState": "q1", "ids": self.ids[pos:pos + lim]}]]
            if name.endswith("/get"):
                ids = args["ids"]
                return [[name, {"state": "st-final", "list": [{"id": x} for x in ids]}]]
            raise AssertionError(name)

    fc = FakeClient(1205)
    st, objs = paginated_fetch_all(fc, CONTACTS, "ContactCard", "acc1", page_size=500, get_chunk=250)
    assert st == "st-final"
    assert len(objs) == 1205
    assert [o["id"] for o in objs] == fc.ids
    query_calls = [c for c in fc.calls if c[0] == "ContactCard/query"]
    get_calls = [c for c in fc.calls if c[0] == "ContactCard/get"]
    assert len(query_calls) == 3
    assert len(get_calls) == 5

    # Test compare_maps exact match and mismatch detection.
    m1 = {"u1": {"hash": "aaa", "data": {"fn": "A"}}, "u2": {"hash": "bbb", "data": {"fn": "B"}}}
    m2 = {"u1": {"hash": "aaa", "data": {"fn": "A"}}, "u2": {"hash": "ccc", "data": {"fn": "B2"}}, "u3": {"hash": "ddd", "data": {"fn": "C"}}}
    assert compare_maps(m1, m1)["exact_match"] is True
    cmp_bad = compare_maps(m1, m2)
    assert cmp_bad["exact_match"] is False
    assert cmp_bad["extra_in_cache"] == ["u3"]
    assert len(cmp_bad["content_mismatches"]) == 1

    # Test stall watchdog log parsing helpers embedded in the driver.
    driver_ns = {}
    helper_block = SESSION_DRIVER_CODE.split("\ndef read_factory_log_lines", 1)[1]
    helper_block = "def read_factory_log_lines" + helper_block.split("\nclass IncrementalSoakLogReader:", 1)[0]
    exec(helper_block, {"os": os, "shutil": shutil, "subprocess": subprocess}, driver_ns)
    sample_lines = [
        "stall watchdog on: limit 200 ms",
        "main loop blocked for at least 312 ms; stack of the blocked thread:",
    ]
    assert driver_ns["watchdog_armed_in_lines"](sample_lines) is True
    assert driver_ns["watchdog_armed_in_lines"](["unrelated line"]) is False
    assert driver_ns["count_stalls_in_lines"](sample_lines) == 1
    assert driver_ns["count_stalls_in_lines"](["unrelated line"]) == 0

    print("PASS: soak-book-cal.sh self-test (duration, regression slope, pagination, comparison, watchdog).")


def main():
    if os.environ.get("SOAK_SELF_TEST") == "1":
        run_self_test()
        return

    stalwart_url, admin_user, admin_pw = load_creds()
    duration_sec = parse_duration(os.environ["DURATION"])
    sample_interval = float(os.environ["SAMPLE_INTERVAL"])
    rate = float(os.environ["RATE"])
    seed = int(os.environ["SEED"])
    pre_contacts = int(os.environ["PRE_SEED_CONTACTS"])
    pre_events = int(os.environ["PRE_SEED_EVENTS"])
    stall_ms = int(os.environ["STALL_MS"])
    soak_load_py = os.environ["SOAK_LOAD_PY"]
    book_module = os.environ["BOOK_MODULE"]
    cal_module = os.environ["CAL_MODULE"]
    keep_scratch = os.environ.get("KEEP_SCRATCH", "0") == "1"
    max_rss_slope = float(os.environ["MAX_RSS_SLOPE_KB_PER_HR"])
    max_fd_slope = float(os.environ["MAX_FD_SLOPE_PER_HR"])
    max_fd_net = int(os.environ["MAX_FD_NET_GROWTH"])
    git_rev = detect_git_rev(os.environ["REPO_ROOT"])

    started_utc = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    output_dir = os.environ.get("OUTPUT_DIR")
    if not output_dir:
        state_base = os.environ.get("XDG_STATE_HOME") or os.path.expanduser("~/.local/state")
        stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
        output_dir = os.path.join(state_base, "evolution-jmap-soak", f"run-{stamp}-{os.getpid()}")
    os.makedirs(output_dir, exist_ok=True)

    # Copy backend shared libraries into separate book and cal module directories
    # and stage soak-load.py into output_dir so concurrent rebuilds or branch changes
    # in the workspace never perturb a 24 h run, and each factory loads only its own plugin.
    mod_dir_book = os.path.join(output_dir, "modules", "book")
    mod_dir_cal = os.path.join(output_dir, "modules", "cal")
    os.makedirs(mod_dir_book, exist_ok=True)
    os.makedirs(mod_dir_cal, exist_ok=True)
    shutil.copy2(book_module, os.path.join(mod_dir_book, "libebookbackendjmap.so"))
    shutil.copy2(cal_module, os.path.join(mod_dir_cal, "libecalbackendjmap.so"))
    staged_soak_py = os.path.join(output_dir, "soak-load.py")
    shutil.copy2(soak_load_py, staged_soak_py)

    scratch_root = os.path.join(output_dir, "xdg")
    xdg_config = os.path.join(scratch_root, "config")
    xdg_data = os.path.join(scratch_root, "data")
    xdg_cache = os.path.join(scratch_root, "cache")
    xdg_runtime = os.path.join(scratch_root, "runtime")
    sources_dir = os.path.join(xdg_config, "evolution", "sources")
    for d in (xdg_config, xdg_data, xdg_cache, xdg_runtime, sources_dir):
        os.makedirs(d, exist_ok=True)
    os.chmod(xdg_runtime, 0o700)

    parsed = urllib.parse.urlsplit(stalwart_url)
    target_host = parsed.hostname
    target_port = parsed.port or (443 if parsed.scheme == "https" else 80)
    relay = TcpRelay(target_host, target_port)

    admin = None
    admin_acc = domain_id = account_id = domain_name = email = user_pw = None
    cleanup_errors = []
    driver_proc = None

    def forward_sigterm(signum, _frame):
        if driver_proc is not None and driver_proc.poll() is None:
            try:
                driver_proc.terminate()
            except OSError:
                pass
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGTERM, forward_sigterm)
    signal.signal(signal.SIGINT, forward_sigterm)

    try:
        print(f"Soak output directory: {output_dir}", flush=True)
        print(f"Git revision: {git_rev}", flush=True)
        print(f"Creating dedicated test account on {stalwart_url}...", flush=True)
        admin, admin_acc, domain_id, account_id, domain_name, email, user_pw = create_temp_account(
            stalwart_url, admin_user, admin_pw
        )
        print(f"Account created: {email} (domain={domain_id}, account={account_id})", flush=True)

        print(f"Pre-seeding {pre_contacts} contacts and {pre_events} recurring events...", flush=True)
        book_id, cal_id = pre_seed_account(stalwart_url, email, user_pw, pre_contacts, pre_events, seed)
        print(f"Pre-seed complete (book_id={book_id}, cal_id={cal_id}).", flush=True)

        book_uid = "jmap-soak-book"
        cal_uid = "jmap-soak-cal"
        for uid, label, group in (
            (book_uid, "JMAP soak address book", "[Address Book]\nBackendName=jmap\n"),
            (cal_uid, "JMAP soak calendar", "[Calendar]\nBackendName=jmap\n"),
        ):
            keyfile = (
                f"[Data Source]\n"
                f"DisplayName={label}\n"
                f"Enabled=true\n\n"
                f"{group}\n"
                f"[Authentication]\n"
                f"Host=127.0.0.1\n"
                f"Port={relay.port}\n"
                f"User={email}\n\n"
                f"[Security]\n"
                f"Method=none\n"
            )
            with open(os.path.join(sources_dir, f"{uid}.source"), "w", encoding="utf-8") as f:
                f.write(keyfile)

        driver_path = os.path.join(output_dir, "driver.py")
        with open(driver_path, "w", encoding="utf-8") as f:
            f.write(SESSION_DRIVER_CODE)

        cfg_path = os.path.join(output_dir, "cfg.json")
        driver_out_path = os.path.join(output_dir, "driver-result.json")
        cfg = {
            "started_utc": started_utc,
            "book_source_uid": book_uid,
            "cal_source_uid": cal_uid,
            "soak_load_py": staged_soak_py,
            "stalwart_url": stalwart_url,
            "user": email,
            "password": user_pw,
            "duration_sec": duration_sec,
            "sample_interval_sec": sample_interval,
            "rate": rate,
            "seed": seed,
            "output_dir": output_dir,
        }
        with open(cfg_path, "w", encoding="utf-8") as f:
            json.dump(cfg, f, indent=2)

        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "LC_ALL": "C",
            "HOME": scratch_root,
            "XDG_CONFIG_HOME": xdg_config,
            "XDG_DATA_HOME": xdg_data,
            "XDG_CACHE_HOME": xdg_cache,
            "XDG_RUNTIME_DIR": xdg_runtime,
            "JMAP_LIVE_SERVER_REBASE_URLS": "1",
            "EDS_ADDRESS_BOOK_MODULES": mod_dir_book,
            "EDS_CALENDAR_MODULES": mod_dir_cal,
            "EVOLUTION_JMAP_LOG": "warn,jmap_backend_core::stall=info",
        }
        if stall_ms > 0:
            env["EVOLUTION_JMAP_STALL_MS"] = str(stall_ms)

        print(f"Starting headless soak (duration={duration_sec:.0f}s, sample_interval={sample_interval:.0f}s, rate={rate} ops/s, stall_ms={stall_ms})...", flush=True)
        driver_proc = subprocess.Popen(
            ["dbus-run-session", "--", sys.executable, driver_path, cfg_path, driver_out_path],
            env=env,
        )
        rc = driver_proc.wait()
        if rc != 0:
            raise RuntimeError(f"soak session driver exited with status {rc}")

        with open(driver_out_path, encoding="utf-8") as f:
            driver_res = json.load(f)

        print("Fetching authoritative server state for final comparison...", flush=True)
        server_book_state, server_contacts = fetch_server_contacts(stalwart_url, email, user_pw, book_id)
        server_cal_state, server_events = fetch_server_events(stalwart_url, email, user_pw, cal_id)

        book_cmp = compare_maps(server_contacts, driver_res["book"]["cache_items"])
        cal_cmp = compare_maps(server_events, driver_res["cal"]["cache_items"])
        driver_res["book"].pop("cache_items", None)
        driver_res["cal"].pop("cache_items", None)

        samples = []
        samples_path = os.path.join(output_dir, "samples.jsonl")
        if os.path.isfile(samples_path):
            with open(samples_path, encoding="utf-8") as sf:
                for line in sf:
                    line = line.strip()
                    if line:
                        samples.append(json.loads(line))

        warmup_sec = 1800.0 if duration_sec >= 7200.0 else 0.0
        book_stats = summarize_series(samples, "book", warmup_sec)
        cal_stats = summarize_series(samples, "cal", warmup_sec)

        report = {
            "started_utc": started_utc,
            "finished_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "git_rev": git_rev,
            "stalwart_url": stalwart_url,
            "account": email,
            "duration_target_sec": duration_sec,
            "duration_actual_sec": driver_res["elapsed_sec"],
            "sample_interval_sec": sample_interval,
            "rate": rate,
            "seed": seed,
            "pre_seed_contacts": pre_contacts,
            "pre_seed_events": pre_events,
            "stall_ms": stall_ms,
            "relay_total_connections": relay.total_conns,
            "soak_load": {
                "total_changes": driver_res["soak_total_changes"],
                "actions": driver_res["soak_actions"],
                "summary": driver_res["soak_summary"],
                "restarts": driver_res["soak_restarts"],
            },
            "book": {
                "crashes": driver_res["crashes"]["book"],
                "stall_warnings": driver_res["book"]["stall_warnings"],
                "stall_watchdog_armed": driver_res["book"]["stall_watchdog_armed"],
                "view_events": driver_res["book"]["view_events"],
                "pre_refresh_sync_tag": driver_res["book"]["pre_refresh_sync_tag"],
                "push_caught_up_before_final_refresh": (driver_res["book"]["pre_refresh_sync_tag"] == server_book_state),
                "server_state": server_book_state,
                "db_final": driver_res["book"]["db_final"],
                "comparison": book_cmp,
                "series": book_stats,
            },
            "cal": {
                "crashes": driver_res["crashes"]["cal"],
                "stall_warnings": driver_res["cal"]["stall_warnings"],
                "stall_watchdog_armed": driver_res["cal"]["stall_watchdog_armed"],
                "view_events": driver_res["cal"]["view_events"],
                "pre_refresh_sync_tag": driver_res["cal"]["pre_refresh_sync_tag"],
                "push_caught_up_before_final_refresh": (driver_res["cal"]["pre_refresh_sync_tag"] == server_cal_state),
                "server_state": server_cal_state,
                "db_final": driver_res["cal"]["db_final"],
                "comparison": cal_cmp,
                "series": cal_stats,
            },
        }
    finally:
        if driver_proc is not None and driver_proc.poll() is None:
            try:
                driver_proc.terminate()
                driver_proc.wait(timeout=10)
            except Exception:
                try:
                    driver_proc.kill()
                except Exception:
                    pass
        relay.close()
        if admin is not None and domain_id and account_id:
            print(f"\nCleaning up account {email}...", flush=True)
            cleanup_errors = cleanup_temp_account(admin, admin_acc, domain_id, account_id)
            if cleanup_errors:
                print(f"Cleanup warnings: {cleanup_errors}", file=sys.stderr, flush=True)
            else:
                print("Account, DKIM keys, and domain removed cleanly.", flush=True)
        if not keep_scratch:
            shutil.rmtree(scratch_root, ignore_errors=True)

    failures = []
    for label in ("book", "cal"):
        section = report[label]
        if section["crashes"]:
            failures.append(f"{label}: {len(section['crashes'])} factory crash(es)")
        if section["stall_warnings"] > 0:
            failures.append(f"{label}: {section['stall_warnings']} main-loop stall warning(s) over {stall_ms} ms")
        if stall_ms > 0 and not section.get("stall_watchdog_armed", False):
            failures.append(f"{label}: stall watchdog did not arm (EVOLUTION_JMAP_STALL_MS={stall_ms})")
        if section["db_final"].get("integrity") != ["ok"]:
            failures.append(f"{label}: SQLite integrity check failed ({section['db_final'].get('integrity')})")
        if not section["comparison"]["exact_match"]:
            failures.append(
                f"{label}: cache vs server mismatch "
                f"(missing={len(section['comparison']['missing_in_cache'])}, "
                f"extra={len(section['comparison']['extra_in_cache'])}, "
                f"diffs={len(section['comparison']['content_mismatches'])})"
            )
        series = section["series"]
        if series.get("steady_span_hours", 0.0) >= 1.0:
            rss_slope = series["vm_rss_kb"]["steady_slope_kb_per_hr"]
            fd_slope = series["fd_count"]["steady_slope_per_hr"]
            fd_net = series["fd_count"]["steady_net"]
            if rss_slope > max_rss_slope:
                failures.append(f"{label}: RSS steady-state slope {rss_slope:.1f} kB/h exceeds {max_rss_slope:.1f} kB/h")
            if fd_slope > max_fd_slope and fd_net > max_fd_net:
                failures.append(f"{label}: FD steady-state growth {fd_slope:.2f} fds/h (net +{fd_net}) exceeds limits")

    if cleanup_errors:
        failures.append(f"cleanup errors: {cleanup_errors}")

    report["cleanup_errors"] = cleanup_errors
    report["failures"] = failures
    report["pass"] = (len(failures) == 0)

    report_path = os.path.join(output_dir, "report.json")
    with open(report_path, "w", encoding="utf-8") as rf:
        json.dump(report, rf, indent=2)

    status_path = os.path.join(output_dir, "status.json")
    with open(status_path, "w", encoding="utf-8") as sf:
        json.dump({
            "state": "passed" if report["pass"] else "failed",
            "started_utc": report["started_utc"],
            "finished_utc": report["finished_utc"],
            "report_path": report_path,
            "failures": failures,
        }, sf, indent=2)

    for label in ("book", "cal"):
        s = report[label]
        c = s["comparison"]
        ser = s["series"]
        print(
            f"[{label}] crashes={len(s['crashes'])} stalls={s['stall_warnings']} "
            f"rss_kb={ser['vm_rss_kb']['initial']}->{ser['vm_rss_kb']['final']} (max {ser['vm_rss_kb']['max']}, slope {ser['vm_rss_kb']['steady_slope_kb_per_hr']} kB/h) "
            f"fd={ser['fd_count']['initial']}->{ser['fd_count']['final']} (max {ser['fd_count']['max']}, slope {ser['fd_count']['steady_slope_per_hr']}/h) "
            f"sqlite={s['db_final'].get('integrity')} "
            f"uids={c['cache_count']}/{c['server_count']} "
            f"missing={len(c['missing_in_cache'])} extra={len(c['extra_in_cache'])} diffs={len(c['content_mismatches'])} "
            f"manifest_match={c['server_manifest_hash'] == c['cache_manifest_hash']} "
            f"sync_tag={s['db_final'].get('sync_tag')}/{s['server_state']} "
            f"push_caught_up={s['push_caught_up_before_final_refresh']}",
            flush=True,
        )
    print(f"Report written to {report_path}", flush=True)

    if not report["pass"]:
        print("FAIL:", file=sys.stderr)
        for item in failures:
            print(f"  - {item}", file=sys.stderr)
        sys.exit(1)
    print("PASS: address book and calendar factories completed soak cleanly.")


if __name__ == "__main__":
    main()
PYEOF
