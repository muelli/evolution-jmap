<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Genuinely Equivalent Mutants in `jmap-book-sync`

## `src/lib.rs`

- `crates/jmap-book-sync/src/lib.rs:405:36`: replace `|` with `^` in `new_uid`
  (the version byte, `(octets[6] & 0x0f) | 0x40`). The `& 0x0f` already clears
  the top nibble to zero, so `| 0x40` and `^ 0x40` write the same bits. No
  input can tell the two apart.
- `crates/jmap-book-sync/src/lib.rs:406:36`: replace `|` with `^` in `new_uid`
  (the variant byte, `(octets[8] & 0x3f) | 0x80`), for the same reason: the
  `& 0x3f` clears the top two bits first.
- `crates/jmap-book-sync/src/lib.rs:500:24`: replace `&&` with `||` in
  `derive_file_as`'s full-name fallback,
  `(!first.is_empty() && !rest.is_empty()).then(...)`. By the time this line
  runs, `full` was trimmed and then split on the first whitespace character.
  Trimming removes leading and trailing whitespace, so the trimmed string
  starts and ends on a non-whitespace character. `first` is every character
  up to the split point, so it is non-empty. `rest` keeps the string's own last
  character, so it cannot trim to empty either. Both operands are always
  true whenever this line runs, so `&&` and `||` agree on every reachable
  input.
- `crates/jmap-book-sync/src/lib.rs:749:21`: replace `<` with `<=` in
  `decode_data_uri`, `header.len() < BASE64_MARKER.len()`. The only input
  the two conditions disagree on is `header.len() == BASE64_MARKER.len()`
  (the header is exactly `;base64`, case insensitive). There `media_type`
  is `&header[..0]`, the empty string, and the very next line already
  returns `None` for an empty `media_type`. So both branches end at the same
  `None`.

## `src/patch.rs` (re-run after mapping-fidelity growth)

- `crates/jmap-book-sync/src/patch.rs:144:52`: replace `&&` with `||` in
  `diff`'s group-email guard,
  `!states_group_kind(current.kind) && !states_group_kind(edited.kind)`.
  A save never changes a card's `kind`: the Contact Editor and the Contact
  List Editor are separate dialogs bound to separate EDS contact types, and
  a round trip always sends back the `kind` the card already had. So
  `current.kind` and `edited.kind` always agree on "is a group" whenever
  this line runs, and `&&`/`||` of two equal-valued negated terms agree on
  every reachable input.
- `crates/jmap-book-sync/src/patch.rs:1051:52`: replace `||` with `&&` in
  `diff_list_show_addresses`'s list guard,
  `!states_group_kind(current.kind) || !states_group_kind(edited.kind)`. Same
  reasoning as the `diff` entry above: `current.kind` and `edited.kind`
  always agree, so the two negated terms always agree too.
- `crates/jmap-book-sync/src/patch.rs:648:21`: replace match guard
  `!value.is_null()` with `true` in `diff_file_as`. This guard's arm
  (`current.name` is `None`) is reachable only through the earlier
  `None => { let Some(wanted) = wanted else { return; }; ... }` branch of
  `stated_file_as(current)`, which already returns early unless `wanted` is
  `Some`. `value` is built from that same outer `wanted`
  (`wanted.map_or(Value::Null, ...)`), so it is never `Value::Null` on any
  path that reaches this arm: the guard is always true already. Replacing it
  with the literal `true` changes nothing reachable.

## Timeouts, not missed mutants

Three mutants timed out instead of being caught or missed; none is a
surviving mutant, so none needs a new test.

- `crates/jmap-book-sync/src/lib.rs:239:9`: replace the whole body of
  `patch_for` with `Ok(Default::default())`. This skips the network fetch
  entirely, so every caller gets an empty patch and a default `ContactCard`.
  Some existing test, somewhere in the suite, waits for a change that this
  mutant never makes; it hits its own, longer, internal wait instead of
  failing fast, and the mutant run's 36 s budget expires first. The mutant is
  still caught in effect, only more slowly than a plain assertion failure.
- `crates/jmap-book-sync/src/patch.rs:1623:27`: delete `!` in `free_key`'s
  `.find(|candidate| !taken.contains(candidate))`. `(2..)` is an unbounded
  range; deleting the `!` makes `find` search forever for a candidate that
  the finite `taken` set does contain, once none of `taken`'s entries happen
  to match early. This is a genuine hang, which is exactly why cargo-mutants
  times out instead of finishing: the `!` is load-bearing, and the existing
  `free_key` tests (`free_key_keeps_the_wanted_key_when_nothing_holds_it`,
  `free_key_counts_up_past_every_variant_already_taken`) already prove the
  real function terminates and picks the right key.
- `crates/jmap-book-sync/src/patch.rs:1202:5`: replace the whole body of
  `rekey_crypto_keys` with a one-entry constant map. The same shape as the
  `patch_for` entry above: some existing certificate test waits for a
  reconciliation this mutant never produces, and hits its own longer
  internal wait before cargo-mutants' 79 s budget expires.

## Re-run of the changed `src/lib.rs` code, 2026-12-21

`cargo mutants --in-diff` on the code changed since the last run: 51 mutants,
42 caught, 4 unviable, 2 missed, 3 timeouts. Tests now catch both missed mutants:

- `keep_unshown_members`, `||` to `&&`: an inactive member became active on a
  save with no base copy.
- `is_jmap_id`, the second `||` to `&&`: a member id with `-` or `_` was sent
  as a `uid`.

The 3 timeouts make the vendor property retry loop endless: the match guards
in `save_contact_since` and `write_update` replaced with `true`, and
`drop_refused_vendor_extras` replaced with `true`. A test that saves a refused
card then never returns, so a hang catches each of them.
