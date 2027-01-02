#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2027 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Remove the suppression for a leak in Camel, when nothing uses it.

The workflow .github/workflows/leak-check.yml runs this script.

Usage:
  drop-camel-rekey-suppression.py unused LOG
      Succeed when no entry matched in the log of a clean, full leak check.
  drop-camel-rekey-suppression.py drop
      Remove the suppression, its use in the test, and this script.
"""

import sys
from pathlib import Path

from suppression_check import parse, unused_entries

ROOT = Path(__file__).resolve().parent.parent
SUPP = ROOT / "ci/lsan-camel-rekey.supp"
TESTS = ROOT / "rust/crates/jmap-mail/tests"
HOOK = TESTS / "common/camel_rekey_leak.rs"
TEST = TESTS / "folder_moved_elsewhere.rs"
USE = '#[path = "common/camel_rekey_leak.rs"]\nmod camel_rekey_leak;\n'


def unused(log):
    groups = parse(SUPP.read_text(), str(SUPP))
    entries = [e for g in groups for e in g.entries]
    return len(unused_entries(groups, log)) == len(entries)


def drop():
    text = TEST.read_text()
    if USE not in text:
        sys.exit(f"{TEST} does not have the expected lines: {USE!r}")
    TEST.write_text(text.replace(USE, ""))
    for path in (SUPP, HOOK, Path(__file__)):
        path.unlink()


def main(argv):
    if len(argv) == 2 and argv[0] == "unused":
        return 0 if unused(Path(argv[1]).read_text(errors="replace")) else 1
    if argv == ["drop"]:
        drop()
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
