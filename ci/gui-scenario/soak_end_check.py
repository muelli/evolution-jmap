# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The end check of the soak run for contacts, events and folders without a role.

The address book and calendar backends keep the JMAP id of each object as
its EDS uid. Thus the cache of a collection must have the same set of uids
as the collection on the server. A series with changed instances has more
rows with one uid, so the check compares the set of uids, not the rows.

The check finds the cache of a collection through the child source of the
collection account: `[Resource] Identity` is the JMAP id of the collection.
"""

import configparser
import os
import sqlite3

PAGE = 256
# The JMAP type and the property that names the collections of an object, for each kind.
KINDS = {
    "contacts": ("ContactCard", "addressBookIds"),
    "events": ("CalendarEvent", "calendarIds"),
}
# The extension of a child source for each kind.
EXTENSIONS = {"Address Book": "contacts", "Calendar": "events"}


def server_members(call, type_name, key, page=PAGE):
    """Return {collection id: set of object ids} of all objects of `type_name` on the server.

    `call(method, arguments)` returns the arguments of the response. `key`
    is the property with the collection ids of an object.
    """
    ids = []
    while True:
        found = call(f"{type_name}/query", {"position": len(ids), "limit": page})["ids"]
        ids.extend(found)
        if len(found) < page:
            break
    members = {}
    for start in range(0, len(ids), page):
        listed = call(f"{type_name}/get", {"ids": ids[start : start + page], "properties": [key]})["list"]
        for item in listed:
            for collection, member in (item.get(key) or {}).items():
                if member is True:
                    members.setdefault(collection, set()).add(item["id"])
    return members


def child_sources(paths):
    """Return {(kind, collection id): source uid} of the jmap address books and calendars in `paths`."""
    found = {}
    for path in paths:
        source = configparser.ConfigParser(interpolation=None, strict=False)
        source.optionxform = str
        try:
            source.read(path, encoding="utf-8")
        except (configparser.Error, UnicodeDecodeError):
            continue
        identity = source.get("Resource", "Identity", fallback=None)
        for extension, kind in EXTENSIONS.items():
            if identity and source.get(extension, "BackendName", fallback=None) == "jmap":
                uid = os.path.splitext(os.path.basename(path))[0]
                found[(kind, identity)] = uid
    return found


def cache_ids(path):
    """Return the set of uids in the EDS cache at `path`, or None when it does not exist."""
    if not os.path.exists(path):
        return None
    database = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=10)
    try:
        # ECalCache keys a changed instance of a series as "<uid>\n<recurrence id>".
        return {key.partition("\n")[0] for (key,) in database.execute("SELECT ECacheUID FROM ECacheObjects")}
    finally:
        database.close()


def compare_ids(label, expected, cached):
    """Return the differences of one collection as text, or an empty list."""
    if cached is None:
        return [f"{label}: the collection is not in the cache"]
    if cached == expected:
        return []
    missing = sorted(expected - cached)
    extra = sorted(cached - expected)
    return [f"{label}: {len(expected)} on the server, {len(cached)} in the cache; "
            f"missing {missing[:20]}, extra {extra[:20]}"]


def object_check(call, kind, sources, cache_dir):
    """Compare each collection of `kind` on the server with its cache under `cache_dir`.

    `sources` is the result of `child_sources`. Return (problems, counts):
    counts is {collection id: {"server": n, "cache": n or None}}. A
    collection with no objects and no cache is not a problem, because the
    reader has nothing to open there.
    """
    type_name, key = KINDS[kind]
    members = server_members(call, type_name, key)
    own = {identity: uid for (source_kind, identity), uid in sources.items() if source_kind == kind}
    problems, counts = [], {}
    for collection in sorted(set(members) | set(own)):
        expected = members.get(collection, set())
        label = f"{kind} {collection}"
        if collection not in own:
            problems.append(f"{label}: no source of Evolution has this collection")
            continue
        cached = cache_ids(os.path.join(cache_dir, own[collection], "cache.db"))
        counts[collection] = {"server": len(expected), "cache": None if cached is None else len(cached)}
        if cached is None and not expected:
            continue
        problems.extend(compare_ids(label, expected, cached))
    return problems, counts


def other_folders(rng, mailboxes, count):
    """Pick at most `count` mailboxes without a role as [(id, name)].

    Only top-level mailboxes whose names have no "/" are picked, so the name
    is also the full name of the folder in the cache. The pick depends only
    on `rng` and the ids, not on the order of `mailboxes`.
    """
    candidates = sorted(
        (box["id"], box["name"])
        for box in mailboxes
        if not box.get("role") and not box.get("parentId") and "/" not in box["name"]
    )
    return rng.sample(candidates, min(count, len(candidates)))
