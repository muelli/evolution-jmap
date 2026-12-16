<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Genuinely Equivalent Mutants in `jmap-cal-sync`

## `src/patch.rs`

- `crates/jmap-cal-sync/src/patch.rs:432:43` and `:433:43`: replace the match
  guards `s.is_empty()` and `m.is_empty()` with `false` in
  `diff_virtual_locations`, for the baseline side (`before_norm`). The baseline
  is the server's event after `event_to_ical` and `ical_to_event`. The writer
  does not write a `LABEL` for an empty `name` and does not write a `FEATURE`
  for an empty `features`. The reader then does not set these members. Thus
  the baseline never holds an empty string or an empty object here, and the
  guards never match. `diff_mapped` computes the baseline itself for `diff`
  and for the base of an edit, so a caller cannot give it a different one.

## `src/attachments.rs`

These mutants are not equivalent. No test catches them because the mock
server has no way to answer an upload with these errors.

- `:323:9`: delete the match arm `Http { status: 413, .. }` in
  `map_upload_error`. The mock refuses an upload over its limit with HTTP 400
  and a `limit` problem, never with HTTP 413.
- `:331:14` and `:332:13`: replace the match guard of the HTTP 400 arm with
  `true`, or its `&&` with `||`. The mock gives HTTP 400 for an upload only
  with the `maxSizeUpload` problem, so the guard is always true in a test.
  A mock option that refuses an upload with another status or problem
  closes these three.
