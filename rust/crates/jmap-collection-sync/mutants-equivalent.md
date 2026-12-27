<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Mutants in `jmap-collection-sync`

`cargo mutants`, 2026-12-06: 193 mutants, 166 caught, 27 unviable, 0 missed.
No surviving mutant to fix or record as equivalent.

`cargo mutants`, 2026-12-21: 203 mutants, 172 caught, 27 unviable, 4 missed.
All 4 were on `shareable`: the `myRights.mayShare` of a shared collection, and of
a created collection. Tests now catch all 4, so no mutant stays to record.

`cargo mutants`, 2026-12-24 (`a0e8408a`): 17 missed, all in `visible_text` and
the joiner rule of `visible_address`. Only `jmap-ui` used them in a test. Unit
tests in `resources.rs` now catch all 17, so no mutant stays to record.
