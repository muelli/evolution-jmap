<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Genuinely Equivalent Mutants in `jmap-mail-sync`

## `src/folder.rs`

- `crates/jmap-mail-sync/src/folder.rs:815:69`: replace `!=` with `==` in
  `FolderTree::walk`, the `children[deep_parent].retain(...)` of the
  `MAX_DEPTH` cut. A mailbox deeper than `MAX_DEPTH` can only have been pushed
  by its parent's visit (roots and cut orphans are pushed at depth 1), so
  `deep_parent` is already visited and its child list has already been pushed.
  `walk` never reads a visited node's `children` again, and nothing after
  `walk` reads `children` at all (`paths` and `assemble` follow `parent`), so
  whatever the retain leaves behind is never observed.
- `crates/jmap-mail-sync/src/folder.rs:833:26`: replace `+` with `*` in
  `FolderTree::walk`, `cut = orphan + 1` becoming `cut = orphan`. `cut` is only
  where the next scan for an unvisited mailbox starts, and `orphan` is visited
  by the time that scan runs, so starting one index earlier finds the same
  mailbox. Only the scan's length changes.

## `src/lib.rs`

- Hand mutation, `crates/jmap-mail-sync/src/lib.rs:416`: in
  `MailSync::messages_as`, give a row to an `Email` whose id the query did
  not list. Such an `Email` never reaches the callback: `jmap-client`
  `keep_requested` drops each object of an `Email/get` answer whose id the
  request did not name (its test
  `keep_requested_drops_unrequested_ids_and_keeps_one_object_without_an_id`).

## Re-run of 2026-12-24 (`a0e8408a`)

5 missed. The 2 `walk` mutants are the entries above, with line numbers of
2026-12-25. Tests now catch the other 3:

- `split_offset`, guard `offset.len() == 4` replaced with `true`: an offset of
  3 digits, `+123`, is no date (`what_is_not_a_date_is_not_read_as_one`).
- `same_subtree`, `||` to `&&` before `!old.subscribed`: a subfolder that
  changes its role in a rename reshapes the list.
- `same_size_in`, `max_size(size + 1)` to `max_size(size * 1)`. The old entry
  here called it equivalent, but only because the mock kept an email of
  exactly `maxSize`. RFC 8621 4.4.1 says the size must be less than
  `maxSize`. The mock now does that, and the 3 `find_import_as` unit tests
  catch the mutant. The entry for `days_from_civil`
  is gone too: that function is in `jmap-proto` now.
