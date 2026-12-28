#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Check that each sanitizer suppression still has its reason.

Each group of entries in ci/lsan.supp and ci/tsan.supp has one line in its
comment that names the library and a version:

    # fixed-in: <library> <first version with the fix>
    # not-fixed: <library> <version that was last checked>

A fix that is on the master branch of the library but in no release is
"not-fixed". The comment above the line names the commit.

A report that comes in every full run also has the line "# each-run".

Usage:
  suppression_check.py format FILE...
      Fail when an entry has no such line. Needs no library.
  suppression_check.py versions FILE...
      Also fail when the installed library has the fixed version or a later
      one (remove the entry), when the installed version of a "not-fixed"
      library is not the checked one (look at the entry again, then update
      the line), or when the library is not found.
  suppression_check.py unused FILE LOG
      List the entries that matched nothing in the sanitizer output in LOG.
      For information only: this mode never fails.
  suppression_check.py each-run FILE LOG
      Fail when an entry with the line "# each-run" matched nothing in LOG.
      Use the log of a full run.

The script reads the installed version with pkg-config. It compares upstream
versions, not distribution revisions.
Known limit: a distribution can backport a fix without a new upstream
version. Only the mode "each-run" sees such a fix.
"""

import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

# The library names of the lines, and the pkg-config module of each. Camel is
# part of EDS, so Camel entries use "eds".
LIBRARIES = {
    "glib": "glib-2.0",
    "eds": "libedataserver-1.2",
    "libical": "libical",
    "fontconfig": "fontconfig",
}

TAG = re.compile(r"^#\s*(fixed-in|not-fixed):\s*(\S+)\s+(\S+)\s*$")
EACH_RUN = re.compile(r"^#\s*each-run\s*$")
VERSION = re.compile(r"^\d+(\.\d+)*")
ENTRY = re.compile(r"^([a-z_]+):(.+)$")


@dataclass
class Tag:
    kind: str
    library: str
    version: str
    line: int


@dataclass
class Entry:
    kind: str
    pattern: str
    line: int

    def __str__(self):
        return f"{self.kind}:{self.pattern}"


@dataclass
class Group:
    path: str
    entries: list = field(default_factory=list)
    tags: list = field(default_factory=list)
    each_run: bool = False

    @property
    def tag(self):
        return self.tags[0] if len(self.tags) == 1 else None

    def where(self):
        return f"{self.path}:{self.entries[0].line}"

    def names(self):
        return ", ".join(str(e) for e in self.entries)


def parse(text, path):
    """Give the groups of a suppressions file.

    A group is the comment lines just above an entry, with no blank line
    between, and the entries that follow them.
    """
    groups = []
    comment = []
    group = None
    for number, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line:
            comment, group = [], None
        elif line.startswith("#"):
            if group is not None:
                comment, group = [], None
            comment.append((number, line))
        else:
            match = ENTRY.match(line)
            kind, pattern = match.groups() if match else ("", line)
            if group is None:
                group = Group(path)
                for tag_line, text_line in comment:
                    tag = TAG.match(text_line)
                    if tag:
                        group.tags.append(Tag(*tag.groups(), tag_line))
                    if EACH_RUN.match(text_line):
                        group.each_run = True
                groups.append(group)
                comment = []
            group.entries.append(Entry(kind, pattern, number))
    return groups


def version_tuple(text):
    """Give the upstream part of a version as numbers, with no trailing zeros."""
    match = VERSION.match(text)
    if not match:
        return None
    parts = [int(p) for p in match.group(0).split(".")]
    while len(parts) > 1 and parts[-1] == 0:
        parts.pop()
    return tuple(parts)


def check_format(groups):
    errors = []
    for group in groups:
        if not group.tags:
            errors.append(
                f"{group.where()}: {group.names()} has no 'fixed-in:' or 'not-fixed:' line"
            )
            continue
        if len(group.tags) > 1:
            errors.append(f"{group.where()}: {group.names()} has more than one version line")
            continue
        tag = group.tag
        if tag.library not in LIBRARIES:
            errors.append(
                f"{group.path}:{tag.line}: unknown library '{tag.library}'"
                f" (known: {', '.join(sorted(LIBRARIES))})"
            )
        if version_tuple(tag.version) is None:
            errors.append(f"{group.path}:{tag.line}: '{tag.version}' is not a version")
    return errors


def pkg_config_version(library):
    """Give the installed upstream version of a library, or None."""
    try:
        result = subprocess.run(
            ["pkg-config", "--modversion", LIBRARIES[library]],
            capture_output=True,
            text=True,
            check=False,
        )
    except FileNotFoundError:
        return None
    return result.stdout.strip() if result.returncode == 0 else None


def check_versions(groups, lookup=pkg_config_version):
    errors = check_format(groups)
    if errors:
        return errors
    for group in groups:
        tag = group.tag
        installed = lookup(tag.library)
        if installed is None or version_tuple(installed) is None:
            errors.append(
                f"{group.where()}: library {tag.library}"
                f" (pkg-config {LIBRARIES[tag.library]}) not found,"
                f" so {group.names()} cannot be checked"
            )
        elif tag.kind == "fixed-in":
            if version_tuple(installed) >= version_tuple(tag.version):
                errors.append(
                    f"{group.where()}: {tag.library} {installed} is installed, and the fix"
                    f" is in {tag.version}: remove {group.names()}"
                )
        elif version_tuple(installed) != version_tuple(tag.version):
            errors.append(
                f"{group.where()}: {tag.library} {installed} is installed, but"
                f" {group.names()} was checked against {tag.version}:"
                f" look at the entry again, then update its line"
            )
    return errors


TSAN_HEADER = re.compile(r"^ThreadSanitizer: Matched \d+ suppressions")
TSAN_USED = re.compile(r"^\s*\d+ ([a-z_]+):(.+?)\s*$")
LSAN_HEADER = re.compile(r"^Suppressions used:")
LSAN_USED = re.compile(r"^\s*\d+\s+\d+\s+(.+?)\s*$")


def used_patterns(log):
    """Give the (kind, pattern) pairs that matched a report in a sanitizer log."""
    used = set()
    mode = None
    for line in log.splitlines():
        if TSAN_HEADER.match(line):
            mode = "tsan"
        elif LSAN_HEADER.match(line):
            mode = "lsan"
        elif mode == "tsan" and TSAN_USED.match(line):
            used.add(TSAN_USED.match(line).groups())
        elif mode == "lsan" and line.strip().startswith("count"):
            continue
        elif mode == "lsan" and LSAN_USED.match(line):
            used.add(("leak", LSAN_USED.match(line).group(1)))
        else:
            mode = None
    return used


def unused_entries(groups, log):
    used = used_patterns(log)
    return [e for g in groups for e in g.entries if (e.kind, e.pattern) not in used]


def check_each_run(groups, log):
    unused = unused_entries([g for g in groups if g.each_run], log)
    return [
        f"{groups[0].path}:{e.line}: {e} matched nothing in a full run:"
        f" if the library has the fix, remove the entry"
        for e in unused
    ]


def main(argv):
    if len(argv) < 2 or argv[0] not in ("format", "versions", "unused", "each-run"):
        print(__doc__, file=sys.stderr)
        return 2
    mode, paths = argv[0], argv[1:]
    if mode == "unused":
        if len(paths) != 2:
            print(__doc__, file=sys.stderr)
            return 2
        supp, log_path = Path(paths[0]), Path(paths[1])
        try:
            log = log_path.read_text(errors="replace")
        except OSError as error:
            print(f"-- no unused list: cannot read {log_path}: {error}")
            return 0
        unused = unused_entries(parse(supp.read_text(), str(supp)), log)
        if unused:
            print(f"-- entries of {supp} that matched nothing in this run (information only):")
            for entry in unused:
                print(f"   {supp}:{entry.line}: {entry}")
        else:
            print(f"-- every entry of {supp} matched a report in this run")
        return 0
    errors = []
    if mode == "each-run":
        if len(paths) != 2:
            print(__doc__, file=sys.stderr)
            return 2
        supp = paths.pop(0)
        log = Path(paths.pop()).read_text(errors="replace")
        errors = check_each_run(parse(Path(supp).read_text(), supp), log)
        paths = [supp]
    else:
        for name in paths:
            groups = parse(Path(name).read_text(), name)
            errors += check_format(groups) if mode == "format" else check_versions(groups)
    for error in errors:
        print(f"FAIL: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"-- suppression lines ({mode}): {', '.join(paths)} pass")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
