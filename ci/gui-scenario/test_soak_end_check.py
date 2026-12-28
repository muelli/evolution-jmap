# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of soak_end_check.py: the end check of the soak run for contacts, events and other folders.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import random
import sqlite3
import tempfile
import unittest

import soak_end_check


def fake_server(objects, page=2):
    """A `call` function for /query and /get of `objects` ({id: properties}), in pages of `page`."""
    calls = []

    def call(method, arguments):
        calls.append((method, arguments))
        kind, _, verb = method.partition("/")
        ids = sorted(objects)
        if verb == "query":
            position = arguments.get("position", 0)
            limit = min(arguments.get("limit", page), page)
            return {"ids": ids[position : position + limit]}
        if verb == "get":
            wanted = arguments["ids"]
            assert len(wanted) <= page, f"{kind}/get asked for {len(wanted)} ids"
            return {"list": [dict(objects[i], id=i) for i in wanted if i in objects]}
        raise AssertionError(method)

    return call, calls


def cache_file(directory, uid, rows):
    """Write an EDS cache.db with `rows` (pairs of ECacheUID and a revision) under `uid`."""
    os.makedirs(os.path.join(directory, uid))
    path = os.path.join(directory, uid, "cache.db")
    database = sqlite3.connect(path)
    database.execute("CREATE TABLE ECacheObjects (ECacheUID TEXT, ECacheREV TEXT, ECacheOBJ TEXT)")
    database.executemany("INSERT INTO ECacheObjects VALUES (?, ?, '')", rows)
    database.commit()
    database.close()
    return path


class ServerMembersTest(unittest.TestCase):
    def test_the_ids_go_to_each_collection_that_has_them_over_all_pages(self):
        call, calls = fake_server({
            "c1": {"addressBookIds": {"b1": True}},
            "c2": {"addressBookIds": {"b1": True, "b2": True}},
            "c3": {"addressBookIds": {"b2": True}},
            "c4": {"addressBookIds": {}},
            "c5": {"addressBookIds": {"b1": False}},
        })
        found = soak_end_check.server_members(call, "ContactCard", "addressBookIds", page=2)
        self.assertEqual(found, {"b1": {"c1", "c2"}, "b2": {"c2", "c3"}})
        self.assertEqual([method for method, _ in calls if method.endswith("/query")], ["ContactCard/query"] * 3)
        gets = [arguments for method, arguments in calls if method.endswith("/get")]
        self.assertTrue(all(arguments["properties"] == ["addressBookIds"] for arguments in gets))

    def test_an_empty_server_has_no_collections(self):
        call, _ = fake_server({})
        self.assertEqual(soak_end_check.server_members(call, "CalendarEvent", "calendarIds"), {})


class ChildSourcesTest(unittest.TestCase):
    def write(self, directory, name, text):
        path = os.path.join(directory, name)
        with open(path, "w", encoding="utf-8") as out:
            out.write(text)
        return path

    def test_an_address_book_and_a_calendar_of_jmap_are_found_by_their_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            paths = [
                self.write(directory, "book1.source",
                           "[Data Source]\nDisplayName=Book\nParent=soak-collection\n\n"
                           "[Address Book]\nBackendName=jmap\n\n[Resource]\nIdentity=b\n"),
                self.write(directory, "cal1.source",
                           "[Data Source]\nDisplayName=100% Cal\nParent=soak-collection\n\n"
                           "[Calendar]\nBackendName=jmap\nColor=#aabbcc\n\n[Resource]\nIdentity=b\n"),
                self.write(directory, "local.source",
                           "[Data Source]\nDisplayName=Personal\n\n[Address Book]\nBackendName=local\n"),
                self.write(directory, "mail.source",
                           "[Data Source]\nDisplayName=Mail\n\n[Mail Account]\nBackendName=jmap\n"),
                self.write(directory, "broken.source", "this is not a key file [\n"),
            ]
            found = soak_end_check.child_sources(paths)
        self.assertEqual(found, {("contacts", "b"): "book1", ("events", "b"): "cal1"})


class CacheIdsTest(unittest.TestCase):
    def test_each_uid_counts_once_also_with_more_rows_for_the_instances_of_a_series(self):
        # ECalCache keys a changed instance as the uid, a line feed and the recurrence id.
        with tempfile.TemporaryDirectory() as directory:
            path = cache_file(directory, "cal1", [("e1", ""), ("e2", ""), ("e2\n20261224T100000", ""),
                                                  ("e3\n20261225T100000", "")])
            self.assertEqual(soak_end_check.cache_ids(path), {"e1", "e2", "e3"})

    def test_a_missing_cache_is_none(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertIsNone(soak_end_check.cache_ids(os.path.join(directory, "none", "cache.db")))


class CompareIdsTest(unittest.TestCase):
    def test_equal_sets_have_no_problem(self):
        self.assertEqual(soak_end_check.compare_ids("contacts b", {"a", "b"}, {"b", "a"}), [])

    def test_a_difference_names_the_counts_and_the_ids(self):
        problems = soak_end_check.compare_ids("contacts b", {"a", "b", "c"}, {"b", "x"})
        self.assertEqual(len(problems), 1)
        self.assertIn("contacts b", problems[0])
        self.assertIn("3 on the server, 2 in the cache", problems[0])
        self.assertIn("missing ['a', 'c']", problems[0])
        self.assertIn("extra ['x']", problems[0])

    def test_no_cache_is_a_problem(self):
        self.assertEqual(soak_end_check.compare_ids("events b", {"a"}, None),
                         ["events b: the collection is not in the cache"])


class ObjectCheckTest(unittest.TestCase):
    def test_each_server_collection_is_compared_with_its_cache(self):
        with tempfile.TemporaryDirectory() as directory:
            cache_file(directory, "book1", [("c1", ""), ("c9", "")])
            sources = {("contacts", "b1"): "book1", ("contacts", "b2"): "book2"}
            call, _ = fake_server({"c1": {"addressBookIds": {"b1": True}},
                                   "c2": {"addressBookIds": {"b2": True}}})
            problems, counts = soak_end_check.object_check(call, "contacts", sources, directory)
        self.assertEqual(counts, {"b1": {"server": 1, "cache": 2}, "b2": {"server": 1, "cache": None}})
        self.assertEqual(len(problems), 2)
        self.assertIn("contacts b1: 1 on the server, 2 in the cache", problems[0])
        self.assertIn("extra ['c9']", problems[0])
        self.assertEqual(problems[1], "contacts b2: the collection is not in the cache")

    def test_an_empty_collection_with_no_cache_is_not_a_problem(self):
        with tempfile.TemporaryDirectory() as directory:
            cache_file(directory, "cal1", [("e1", "")])
            call, _ = fake_server({"e1": {"calendarIds": {"c1": True}}})
            sources = {("events", "c1"): "cal1", ("events", "c2"): "cal2"}
            problems, counts = soak_end_check.object_check(call, "events", sources, directory)
        self.assertEqual(problems, [])
        self.assertEqual(counts, {"c1": {"server": 1, "cache": 1}, "c2": {"server": 0, "cache": None}})

    def test_a_cache_that_keeps_objects_of_an_emptied_collection_is_a_problem(self):
        with tempfile.TemporaryDirectory() as directory:
            cache_file(directory, "book1", [("c1", "")])
            call, _ = fake_server({})
            problems, _ = soak_end_check.object_check(call, "contacts", {("contacts", "b1"): "book1"}, directory)
        self.assertEqual(len(problems), 1)
        self.assertIn("contacts b1: 0 on the server, 1 in the cache", problems[0])

    def test_a_collection_with_no_child_source_is_a_problem(self):
        with tempfile.TemporaryDirectory() as directory:
            call, _ = fake_server({"e1": {"calendarIds": {"c1": True}}})
            problems, _ = soak_end_check.object_check(call, "events", {}, directory)
        self.assertEqual(problems, ["events c1: no source of Evolution has this collection"])


class OtherFoldersTest(unittest.TestCase):
    MAILBOXES = [
        {"id": "m1", "name": "Inbox", "role": "inbox", "parentId": None},
        {"id": "m2", "name": "Projects-101", "role": None, "parentId": None},
        {"id": "m3", "name": "Archive-202", "role": None, "parentId": None},
        {"id": "m4", "name": "Child", "role": None, "parentId": "m2"},
        {"id": "m5", "name": "a/b", "role": None, "parentId": None},
        {"id": "m6", "name": "Notes-303", "role": None, "parentId": None},
    ]

    def test_only_top_level_folders_without_a_role_or_a_slash_are_picked(self):
        picked = soak_end_check.other_folders(random.Random(1), self.MAILBOXES, 10)
        self.assertEqual(sorted(picked), [("m2", "Projects-101"), ("m3", "Archive-202"), ("m6", "Notes-303")])

    def test_at_most_count_folders_and_the_same_seed_picks_the_same(self):
        first = soak_end_check.other_folders(random.Random(7), self.MAILBOXES, 2)
        self.assertEqual(len(first), 2)
        self.assertEqual(first, soak_end_check.other_folders(random.Random(7), list(reversed(self.MAILBOXES)), 2))


if __name__ == "__main__":
    unittest.main()
