<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Genuinely Equivalent Mutants in `jmap-cal-sync`

## `src/patch.rs`

- `crates/jmap-cal-sync/src/patch.rs:612:43` and `:613:43`: replace the match
  guards `s.is_empty()` and `m.is_empty()` with `false` in
  `diff_virtual_locations`, for the baseline side (`before_norm`). The baseline
  is the server's event after `event_to_ical` and `ical_to_event`. The writer
  does not write a `LABEL` for an empty `name` and does not write a `FEATURE`
  for an empty `features`. The reader then does not set these members. Thus
  the baseline never holds an empty string or an empty object here, and the
  guards never match. `diff_mapped` computes the baseline itself for `diff`
  and for the base of an edit, so a caller cannot give it a different one.
- `:122:22` and `:122:40`: replace the match guard
  `!patch.is_empty() && shown != baseline` with `true`, or `&&` with `||`, in
  `diff_mapped`. The guard only saves work. `without_unedited_text` keeps no
  path of an empty patch. When `shown` is `baseline`, `diff_from` gives the
  same patch again, so each path stays.
- `:979:27`: replace the match guard `was == now` with `false` in
  `diff_alerts`. Since `kept_alert`, an unchanged reminder goes back as the
  server has it, so the patch writes the same value again. The test
  `an_unchanged_reminder_beside_one_the_component_could_not_show_is_not_sent`
  was red with this mutant before `kept_alert`.

## `src/attachments.rs`

These mutants time out; they do not survive. Each one makes a loop in the
choice of a file name or a link key run for a very long time or never end, so
the test that reaches it hangs.

- `:154:19`: delete `!` in `local_names`. Each new name is free, so the
  loop continues.
- `:165:5`, `:179:5`, `:194:5`: `local_name`, `cache_name` or
  `replace_unsafe` gives a fixed name. Each next name is taken, so
  `while !taken.insert(..)` never ends.
- `:197:25`: delete `!` in `replace_unsafe`. Almost each ASCII character
  becomes `_`, so most next names are taken too.
- `:535:15`: replace `+=` with `*=` in `alloc_link_key`. The index stays 1,
  so the loop never finds a free key when `a1` is taken.
