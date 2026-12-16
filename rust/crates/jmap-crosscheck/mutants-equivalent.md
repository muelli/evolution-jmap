<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Mutants in `jmap-crosscheck`

`cargo mutants`, 2026-12-06: 99 mutants, 95 caught, 2 unviable, 2 timeout, 0 missed.
No surviving mutant to fix or record as equivalent.

The 2 timeouts (`year_window`, `-` to `/` and `+` to `*`) make the compared
window huge, so the test suite hangs instead of failing: caught, not missed.
