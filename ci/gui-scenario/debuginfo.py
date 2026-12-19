# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Fetch debug info for the crashed thread of Evolution under gdb.

The GUI image has no debug symbols. evolution.gdb calls attach() after a
fatal signal. attach() fetches the debug file of each library on the top
frames from a debuginfod server, by build ID, and gives it to gdb. Only these
libraries are fetched: a fetch of all libraries at startup takes too long.
"""

import io
import mmap
import os
import re
import struct
import tarfile
import tempfile
import urllib.request

# Ubuntu's server also has the files of the amd64v3 packages.
DEFAULT_URLS = "https://debuginfod.ubuntu.com"
# Ubuntu's server often stops a body early. Its headers name the .ddeb that
# holds the file, and this pool serves that .ddeb in full.
_DDEB_MIRROR = "/srv/debug-mirror/ddebs/"
_DDEB_POOL = "http://ddebs.ubuntu.com/pool/"
_BUILD_ID = re.compile(r"[0-9a-f]{2,}")
_MAX_BYTES = 512 << 20
_TIMEOUT = 30


def fetch(build_id, cache, urls, opener=urllib.request.urlopen, max_bytes=_MAX_BYTES):
    """Return the path of the debug file of build_id, or None.

    urls is a space-separated list of debuginfod servers, as in DEBUGINFOD_URLS.
    The file lands in cache/.build-id/, the layout of a gdb debug-file-directory.
    The dwz file that the debug file names also lands there, so gdb finds it.
    """
    path = _download(build_id, cache, urls, opener, max_bytes)
    if path is not None:
        dwz = _altlink(path)
        if dwz is not None:
            _download(dwz, cache, urls, opener, max_bytes)
    return path


def _download(build_id, cache, urls, opener, max_bytes):
    if not _BUILD_ID.fullmatch(build_id):
        return None
    path = os.path.join(cache, ".build-id", build_id[:2], build_id[2:] + ".debug")
    if os.path.exists(path):
        return path
    for url in urls.split():
        try:
            response = opener(f"{url.rstrip('/')}/buildid/{build_id}/debuginfo", timeout=_TIMEOUT)
        except OSError:
            continue
        with response:
            length = response.headers.get("Content-Length")
            if length is not None and int(length) > max_bytes:
                continue
            data = response.read(max_bytes + 1)
        if len(data) > max_bytes:
            continue
        # read() gives a short body without an error when the connection drops.
        if length is not None and len(data) != int(length):
            data = _from_archive(response.headers, opener, max_bytes)
            if data is None:
                continue
        os.makedirs(os.path.dirname(path), exist_ok=True)
        # The rename keeps a partial file out of the cache when a download stops.
        fd, part = tempfile.mkstemp(dir=os.path.dirname(path))
        with os.fdopen(fd, "wb") as f:
            f.write(data)
        os.replace(part, path)
        return path
    return None


def _from_archive(headers, opener, max_bytes):
    """Return the debug file from the .ddeb that the debuginfod headers name, or None."""
    archive = headers.get("X-Debuginfod-Archive") or ""
    member = headers.get("X-Debuginfod-File")
    if not member or not archive.startswith(_DDEB_MIRROR) or not archive.endswith(".ddeb"):
        return None
    try:
        response = opener(_DDEB_POOL + archive[len(_DDEB_MIRROR) :], timeout=_TIMEOUT)
        with response:
            length = response.headers.get("Content-Length")
            ddeb = response.read(max_bytes + 1)
    except OSError:
        return None
    if len(ddeb) > max_bytes or (length is not None and len(ddeb) != int(length)):
        return None
    return _ddeb_member(ddeb, member.lstrip("/"), max_bytes)


def _ddeb_member(ddeb, name, max_bytes):
    """Return the file `name` from the data.tar of a .ddeb (an ar archive), or None."""
    if not ddeb.startswith(b"!<arch>\n"):
        return None
    at = 8
    while at + 60 <= len(ddeb):
        header = ddeb[at : at + 60]
        try:
            size = int(header[48:58])
        except ValueError:
            return None
        at += 60
        if header[:16].rstrip().rstrip(b"/").startswith(b"data.tar"):
            try:
                with tarfile.open(fileobj=io.BytesIO(ddeb[at : at + size]), mode="r:*") as tar:
                    for info in tar:
                        if info.isfile() and info.name.lstrip("./") == name:
                            if info.size > max_bytes:
                                return None
                            return tar.extractfile(info).read()
            except Exception:
                # tarfile.TarError, OSError or a decompressor error: a broken archive.
                return None
            return None
        at += size + size % 2
    return None


def _altlink(path):
    """Return the build ID in the .gnu_debugaltlink section of an ELF64 file, or None."""
    try:
        with open(path, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
            if data[:6] != b"\x7fELF\x02\x01":
                return None
            (shoff,) = struct.unpack_from("<Q", data, 0x28)
            shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x3A)
            sections = [
                struct.unpack_from("<IIQQQQ", data, shoff + i * shentsize) for i in range(shnum)
            ]
            names = sections[shstrndx][4]
            for name, _, _, _, offset, size in sections:
                start = names + name
                if data[start : data.find(b"\0", start)] == b".gnu_debugaltlink":
                    content = data[offset : offset + size]
                    return content[content.index(b"\0") + 1 :].hex() or None
    except (OSError, struct.error, ValueError, IndexError):
        return None
    return None

def attach(gdb, fetcher, limit=16):
    """Give gdb the debug files of the libraries on the top frames.

    fetcher takes a build ID and returns a path or None. Returns the lines
    for the log.
    """
    # Collect first: new symbols make gdb drop its frames.
    objfiles = []
    frame = gdb.newest_frame()
    progspace = gdb.current_progspace()
    for _ in range(limit):
        if frame is None:
            break
        objfile = progspace.objfile_for_address(frame.pc())
        if (
            objfile is not None
            and objfile.build_id
            and frame.find_sal().symtab is None
            and objfile not in objfiles
        ):
            objfiles.append(objfile)
        try:
            frame = frame.older()
        except Exception:
            # gdb.error: the unwinder found no older frame.
            break
    lines = []
    for objfile in objfiles:
        path = fetcher(objfile.build_id)
        if path is None:
            lines.append(f"gdb: no debug info for {objfile.filename} (build ID {objfile.build_id})")
            continue
        objfile.add_separate_debug_file(path)
        lines.append(f"gdb: debug info for {objfile.filename}: {path}")
    return lines
