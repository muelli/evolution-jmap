<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Mutants in `jmap-backend-collection-module`

`cargo mutants`, 2026-12-07: 0 mutants found.

The crate has only the two `#[unsafe(no_mangle)]` entry points that EDS
resolves by name. Each body is one unconditional delegating call, with no
branch, no return value and no comparison to mutate. No test gap to close.
