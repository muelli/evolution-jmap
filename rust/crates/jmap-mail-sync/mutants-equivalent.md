<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Genuinely Equivalent Mutants in `jmap-mail-sync`

## `src/folder.rs`

- `crates/jmap-mail-sync/src/folder.rs:475:69`: replace `!=` with `==` in
  `FolderTree::walk`, the `children[deep_parent].retain(...)` of the
  `MAX_DEPTH` cut. A mailbox deeper than `MAX_DEPTH` can only have been pushed
  by its parent's visit (roots and cut orphans are pushed at depth 1), so
  `deep_parent` is already visited and its child list has already been pushed.
  `walk` never reads a visited node's `children` again, and nothing after
  `walk` reads `children` at all (`paths` and `assemble` follow `parent`), so
  whatever the retain leaves behind is never observed.
- `crates/jmap-mail-sync/src/folder.rs:493:26`: replace `+` with `*` in
  `FolderTree::walk`, `cut = orphan + 1` becoming `cut = orphan`. `cut` is only
  where the next scan for an unvisited mailbox starts, and `orphan` is visited
  by the time that scan runs, so starting one index earlier finds the same
  mailbox. Only the scan's length changes.

## `src/date.rs`

- `crates/jmap-mail-sync/src/date.rs:213:49`: replace `-` with `+`, and with
  `/`, in `days_from_civil`, the `year - 399` of the negative-year era.
  `days_from_civil` is only called by `epoch_seconds`, after `YEARS` has
  bounded the year to 1..=9999, and the March shift lowers it by at most one,
  to 0. So the year is never negative and that branch never runs.

## `src/lib.rs`

- `crates/jmap-mail-sync/src/lib.rs:1361:32`: replace `+` with `*` in
  `MailSync::same_size_in`, `max_size(size + 1)` becoming `max_size(size * 1)`
  (`max_size(size)`). Both callers (`find_import_as`, `find_earlier_send`)
  only ever use this filter through `copies_of`, which keeps a candidate only
  when `email.size == Some(size)` exactly, the same `size` this filter is
  built from. `max_size(size)` still admits that exact size (the mock's
  `max_size` check is `size > max_size`), so the one candidate that can ever
  survive the local check is fetched either way; the wider bound only changes
  how many larger candidates `copies_of` fetches and then discards itself.

- Hand mutation, `crates/jmap-mail-sync/src/lib.rs:416`: in
  `MailSync::messages_as`, give a row to an `Email` whose id the query did
  not list. Such an `Email` never reaches the callback: `jmap-client`
  `keep_requested` drops each object of an `Email/get` answer whose id the
  request did not name (its test
  `keep_requested_drops_unrequested_ids_and_keeps_one_object_without_an_id`).
