<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# NEWS

## 0.8.2 (unreleased)

`0.8.2-rc1` (2026-12-13) is the first release candidate for 0.8.2.
`0.8.2-rc2` (2026-12-16) is the second.
`0.8.2-rc3` (2026-12-22) is the third.
`0.8.2-rc4` (2026-12-24) is the fourth.

- A contact or an event that has a NUL character in a text on the server
  could not be changed: each save failed with the message that it changed
  on the server. Now the save works.
- A message that was removed on the server came back after a restart
  when the local mail cache could not delete it, for example while
  another program held the cache open. Now the next refresh removes it.
