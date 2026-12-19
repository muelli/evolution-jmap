# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of debuginfo.py.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import io
import os
import struct
import tarfile
import tempfile
import unittest
import urllib.error

from debuginfo import attach, fetch

BUILD_ID = "ca7f47b6343e5c66a6442e56ab75a77ba1c31cef"
DWZ_ID = "6f9612ae24a9dcc9e37ff2065afeac85c009dee5"


def elf(sections):
    """Return a minimal ELF64 file with the named sections."""
    names = b"\0.shstrtab\0" + b"".join(name.encode() + b"\0" for name, _ in sections)
    body = names + b"".join(data for _, data in sections)
    shoff = 64 + len(body)
    headers = [bytes(64), struct.pack("<IIQQQQIIQQ", 1, 3, 0, 0, 64, len(names), 0, 0, 1, 0)]
    name_at, data_at = 11, 64 + len(names)
    for name, data in sections:
        headers.append(struct.pack("<IIQQQQIIQQ", name_at, 1, 0, 0, data_at, len(data), 0, 0, 1, 0))
        name_at += len(name) + 1
        data_at += len(data)
    ident = b"\x7fELF\x02\x01\x01" + bytes(9)
    header = ident + struct.pack(
        "<HHIQQQIHHHHHH", 1, 62, 1, 0, 0, shoff, 0, 64, 0, 0, 64, len(headers), 1
    )
    return header + body + b"".join(headers)


def altlink(build_id):
    return elf(
        [
            (".debug_info", b"x"),
            (".gnu_debugaltlink", b"/usr/lib/debug/.dwz/x.debug\0" + bytes.fromhex(build_id)),
        ]
    )


def cached(cache, build_id):
    return os.path.join(cache, ".build-id", build_id[:2], build_id[2:] + ".debug")


class Response(io.BytesIO):
    def __init__(self, data, length=None, headers=None):
        super().__init__(data)
        self.headers = dict(headers or {})
        if length is not None:
            self.headers["Content-Length"] = str(length)
        self.was_read = False

    def read(self, *args):
        self.was_read = True
        return super().read(*args)


class Opener:
    """Answer each URL from a table; record the URLs asked for."""

    def __init__(self, answers):
        self.answers = answers
        self.asked = []

    def __call__(self, url, timeout):
        self.asked.append(url)
        answer = self.answers.get(url)
        if answer is None:
            raise urllib.error.HTTPError(url, 404, "Not Found", {}, None)
        return answer


def ddeb(files):
    """Return a .ddeb (an ar archive) whose data.tar.zst holds files."""
    tar = io.BytesIO()
    with tarfile.open(fileobj=tar, mode="w:zst") as t:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))
    out = b"!<arch>\n"
    for name, data in [("debian-binary", b"2.0\n"), ("data.tar.zst", tar.getvalue())]:
        out += f"{name:<16}{0:<12}{0:<6}{0:<6}{644:<8}{len(data):<10}`\n".encode() + data
        out += b"\n" * (len(data) % 2)
    return out


ARCHIVE = "/srv/debug-mirror/ddebs/universe/e/evolution/libevolution-dbgsym_3.56.2-9_amd64.ddeb"
DDEB_URL = "http://ddebs.ubuntu.com/pool/universe/e/evolution/libevolution-dbgsym_3.56.2-9_amd64.ddeb"
MEMBER = f"/usr/lib/debug/.build-id/{BUILD_ID[:2]}/{BUILD_ID[2:]}.debug"


def url(base, build_id=BUILD_ID):
    return f"{base}/buildid/{build_id}/debuginfo"


class FetchTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.cache = self.dir.name

    def test_the_debug_file_lands_in_the_cache(self):
        opener = Opener({url("https://a.example"): Response(b"ELF")})
        path = fetch(BUILD_ID, self.cache, "https://a.example", opener)
        self.assertEqual(path, cached(self.cache, BUILD_ID))
        with open(path, "rb") as f:
            self.assertEqual(f.read(), b"ELF")

    def test_a_cached_file_needs_no_download(self):
        path = cached(self.cache, BUILD_ID)
        os.makedirs(os.path.dirname(path))
        with open(path, "wb") as f:
            f.write(b"ELF")
        opener = Opener({})
        self.assertEqual(fetch(BUILD_ID, self.cache, "https://a.example", opener), path)
        self.assertEqual(opener.asked, [])

    def test_the_next_server_answers_when_the_first_has_no_file(self):
        opener = Opener({url("https://b.example"): Response(b"ELF")})
        path = fetch(BUILD_ID, self.cache, "https://a.example/ https://b.example", opener)
        self.assertEqual(opener.asked, [url("https://a.example"), url("https://b.example")])
        self.assertIsNotNone(path)

    def test_no_server_has_the_file(self):
        opener = Opener({})
        self.assertIsNone(fetch(BUILD_ID, self.cache, "https://a.example", opener))
        self.assertEqual(os.listdir(self.cache), [])

    def test_a_file_over_the_size_limit_is_not_kept(self):
        opener = Opener({url("https://a.example"): Response(b"ELF" * 10)})
        self.assertIsNone(
            fetch(BUILD_ID, self.cache, "https://a.example", opener, max_bytes=16)
        )
        self.assertEqual(os.listdir(self.cache), [])

    def test_a_stated_length_over_the_limit_stops_before_the_body(self):
        response = Response(b"ELF", length=1 << 40)
        opener = Opener({url("https://a.example"): response})
        self.assertIsNone(fetch(BUILD_ID, self.cache, "https://a.example", opener))
        self.assertFalse(response.was_read)

    def test_a_body_shorter_than_its_stated_length_is_not_kept(self):
        opener = Opener({url("https://a.example"): Response(b"EL", length=3)})
        self.assertIsNone(fetch(BUILD_ID, self.cache, "https://a.example", opener))
        self.assertEqual(os.listdir(self.cache), [])

    def test_the_next_server_answers_when_the_first_body_is_short(self):
        opener = Opener(
            {
                url("https://a.example"): Response(b"EL", length=3),
                url("https://b.example"): Response(b"ELF", length=3),
            }
        )
        path = fetch(BUILD_ID, self.cache, "https://a.example https://b.example", opener)
        with open(path, "rb") as f:
            self.assertEqual(f.read(), b"ELF")

    def short_with_archive(self):
        return Response(
            b"EL",
            length=3,
            headers={"X-Debuginfod-Archive": ARCHIVE, "X-Debuginfod-File": MEMBER},
        )

    def test_a_short_body_gets_the_file_from_the_archive_it_names(self):
        opener = Opener(
            {
                url("https://a.example"): self.short_with_archive(),
                DDEB_URL: Response(ddeb({"." + MEMBER: b"ELF"})),
            }
        )
        path = fetch(BUILD_ID, self.cache, "https://a.example", opener)
        self.assertEqual(opener.asked, [url("https://a.example"), DDEB_URL])
        with open(path, "rb") as f:
            self.assertEqual(f.read(), b"ELF")

    def test_an_archive_without_the_file_gives_nothing(self):
        opener = Opener(
            {
                url("https://a.example"): self.short_with_archive(),
                DDEB_URL: Response(ddeb({"./usr/lib/debug/other.debug": b"ELF"})),
            }
        )
        self.assertIsNone(fetch(BUILD_ID, self.cache, "https://a.example", opener))
        self.assertEqual(os.listdir(self.cache), [])

    def test_a_short_archive_gives_nothing(self):
        data = ddeb({"." + MEMBER: b"ELF"})
        opener = Opener(
            {
                url("https://a.example"): self.short_with_archive(),
                DDEB_URL: Response(data[:-1], length=len(data)),
            }
        )
        self.assertIsNone(fetch(BUILD_ID, self.cache, "https://a.example", opener))

    def test_a_file_in_the_archive_over_the_size_limit_is_not_kept(self):
        opener = Opener(
            {
                url("https://a.example"): self.short_with_archive(),
                DDEB_URL: Response(ddeb({"." + MEMBER: b"ELF" * 100})),
            }
        )
        self.assertIsNone(
            fetch(BUILD_ID, self.cache, "https://a.example", opener, max_bytes=290)
        )

    def test_an_archive_outside_the_ddeb_mirror_is_not_asked_for(self):
        response = Response(
            b"EL",
            length=3,
            headers={"X-Debuginfod-Archive": "/elsewhere/x.ddeb", "X-Debuginfod-File": MEMBER},
        )
        opener = Opener({url("https://a.example"): response})
        self.assertIsNone(fetch(BUILD_ID, self.cache, "https://a.example", opener))
        self.assertEqual(opener.asked, [url("https://a.example")])

    def test_the_supplementary_dwz_file_lands_by_its_build_id(self):
        # gdb finds the dwz file by build ID under its debug-file-directory.
        opener = Opener(
            {
                url("https://a.example"): Response(altlink(DWZ_ID)),
                url("https://a.example", DWZ_ID): Response(b"DWZ"),
            }
        )
        fetch(BUILD_ID, self.cache, "https://a.example", opener)
        with open(cached(self.cache, DWZ_ID), "rb") as f:
            self.assertEqual(f.read(), b"DWZ")

    def test_a_debug_file_with_no_altlink_needs_no_second_fetch(self):
        opener = Opener({url("https://a.example"): Response(elf([(".debug_info", b"x")]))})
        self.assertIsNotNone(fetch(BUILD_ID, self.cache, "https://a.example", opener))
        self.assertEqual(opener.asked, [url("https://a.example")])

    def test_a_build_id_that_is_not_hex_is_refused(self):
        opener = Opener({})
        self.assertIsNone(fetch("../../etc", self.cache, "https://a.example", opener))
        self.assertEqual(opener.asked, [])


class Objfile:
    def __init__(self, name, build_id):
        self.filename = name
        self.build_id = build_id
        self.added = []

    def add_separate_debug_file(self, path):
        self.added.append(path)


class Frame:
    def __init__(self, pc, symbolised, older=None):
        self._pc = pc
        self._symbolised = symbolised
        self._older = older

    def pc(self):
        return self._pc

    def find_sal(self):
        return type("Sal", (), {"symtab": object() if self._symbolised else None})()

    def older(self):
        if isinstance(self._older, Exception):
            raise self._older
        return self._older


class Gdb:
    """The part of the gdb module that attach() uses."""

    def __init__(self, frames, objfiles):
        self.objfiles = objfiles
        newest = None
        for pc, symbolised in reversed(frames):
            newest = Frame(pc, symbolised, newest)
        self.newest = newest

    def newest_frame(self):
        return self.newest

    def current_progspace(self):
        objfiles = self.objfiles

        class Progspace:
            def objfile_for_address(self, pc):
                return objfiles.get(pc)

        return Progspace()


class AttachTest(unittest.TestCase):
    def test_each_library_without_symbols_on_the_stack_gets_its_debug_file(self):
        util = Objfile("/usr/lib/evolution/libevolution-util.so.0", "aa")
        bridge = Objfile("/usr/lib/libatk-bridge-2.0.so.0", "bb")
        ours = Objfile("/usr/lib/evolution/modules/module-jmap.so", "cc")
        gdb = Gdb(
            [(1, False), (2, False), (3, False), (4, True), (5, False)],
            {1: util, 2: util, 3: bridge, 4: ours, 5: None},
        )
        fetched = []

        def fetcher(build_id):
            fetched.append(build_id)
            return f"/cache/{build_id}" if build_id == "aa" else None

        lines = attach(gdb, fetcher)
        self.assertEqual(fetched, ["aa", "bb"])
        self.assertEqual(util.added, ["/cache/aa"])
        self.assertEqual(bridge.added, [])
        self.assertEqual(ours.added, [])
        self.assertEqual(
            lines,
            [
                "gdb: debug info for /usr/lib/evolution/libevolution-util.so.0: /cache/aa",
                "gdb: no debug info for /usr/lib/libatk-bridge-2.0.so.0 (build ID bb)",
            ],
        )

    def test_a_library_with_no_build_id_is_skipped(self):
        anonymous = Objfile("/tmp/x.so", None)
        gdb = Gdb([(1, False)], {1: anonymous})
        self.assertEqual(attach(gdb, lambda build_id: self.fail("fetched")), [])

    def test_only_the_top_frames_are_looked_at(self):
        objfiles = {pc: Objfile(f"/lib{pc}.so", f"{pc:02x}") for pc in range(40)}
        gdb = Gdb([(pc, False) for pc in range(40)], objfiles)
        fetched = []
        attach(gdb, lambda build_id: fetched.append(build_id), limit=3)
        self.assertEqual(fetched, ["00", "01", "02"])

    def test_an_unwinder_error_ends_the_walk(self):
        util = Objfile("/usr/lib/evolution/libevolution-util.so.0", "aa")
        gdb = Gdb([(1, False)], {1: util})
        gdb.newest._older = RuntimeError("Cannot access memory")
        fetched = []
        attach(gdb, lambda build_id: fetched.append(build_id))
        self.assertEqual(fetched, ["aa"])


if __name__ == "__main__":
    unittest.main()
