<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Equivalent or out-of-scope mutants in `jmap-ui`

## `src/undo_delete/shell_ext.rs`

`<impl Drop for UndoData>::drop` survives replaced with `()`. The body releases
the references to the source and the shell content that `show` took. Under the
mutant, each closed info bar leaks these two objects. Only `show` makes an
`UndoData`, and `show` needs a live `EShellView` with its shell content. No test
in this crate makes a widget (see `evo-sys/tests/gtk.rs`), and `jmap-functional`
runs EDS without Evolution. Thus no test here can see the leak. Out of scope.

## `src/send_later/extension.rs`

`dispatch_activation` survives replaced with `()`. The function only gives the
choice of `chosen` to `activate` or `activate_custom`. Both need a live
composer, and a composer needs the Evolution shell. Tests of `chosen` cover the
decision. The GUI scenario `send-later` fails under the mutant: the click
schedules nothing, and the To field does not lock. Out of scope for the crate
tests.

`<impl Drop for Busy>::drop` survives replaced with `()`. Under the mutant, the
composer activity stays alive, and the composer stays locked. `Busy::start`
needs a live composer, as above. The GUI scenario `send-later` fails under the
mutant: "the To field stays locked after the refusal". Out of scope for the
crate tests.

The `#[cfg(evolution_eui_manager)]` variant of `ui_definition` survives replaced
with `Default::default()` on a 3.52 build, because that build does not compile
it. On a 3.55+ build, `the_menu_definition_names_every_action` tests it. Out of
scope on 3.52.

## `src/snooze/action.rs`

`warn_dialog` survives replaced with `()`. The function shows a modal GTK
dialog and runs it until the user closes it. No test in this crate makes a
widget, and a modal dialog blocks a test. Tests of `snooze_all` cover the
error that goes into the dialog. Out of scope.

`SendStore::as_ptr` survives replaced with `Default::default()` (a null
store). Under the mutant, the refresh of the open folders and of the folder
list after a snooze does nothing. Only a reader with a live JMAP `CamelStore`
reaches it. The GUI scenario `snooze` fails under the mutant: "the Snoozed
folder in the folder tree" times out. Out of scope for the crate tests.

`<impl Drop for SendStore>::drop` survives replaced with `()`. The body
releases the store reference that `jmap_store_of` gave. Under the mutant, each
snooze leaks one reference to a store that the session keeps alive anyway. No
test can see this leak, except LeakSanitizer in a full Evolution. Out of scope.

## `src/send_later/schedule.rs`

In `resolve`, the filter `*seconds > 0` survives replaced with `>=`. The three
helpers `next_at_hour`, `next_workday` and `next_monday` return only a target
that is strictly later than `now` in whole Unix seconds. Thus `hold` is always 1 or more, and
the filter never sees 0. The filter is a guard against a defective clock.
Equivalent.

## `src/link.rs`

`AccountLink::refresh_token` survives replaced with `false`. To kill it, a test
must get a new OAuth 2.0 access token for a source. Only a running EDS registry
with its OAuth 2.0 service gives one, and `jmap-functional` does not load this
crate. `tests/link.rs` kills the `true` variant. Out of scope.

## `src/filters/page.rs`

`<impl Drop for UiState>::drop` survives replaced with `()`. The body releases
what the page holds outside its widget tree. `build_widgets` connects
`on_page_destroy` right after it sets the state, and that handler releases the
same things first. GTK 3 emits `destroy` in `gtk_widget_dispose`, before the
finalize that frees the state. Thus `drop` finds nothing left to release.
Equivalent.

## `src/filters/completion.rs`

In `word_under_cursor`, `start > 0` survives replaced with `start >= 0`. At
`start == 0`, the slice `text[..0]` is empty, and an empty text never ends
with `:`. Thus the two conditions give the same result. Equivalent.

## `src/vacation/settings.rs`

In `write_to_registry`, `delete !` in `if !error.is_null()` survives. The
message is read before this check, so the result stays the same. The mutant
only leaks the `GError` of a failed write. Only LeakSanitizer
(`ci/leak-check.sh`) can see the leak. Out of scope for a unit test.

In `load_remembered_script`, the match guard `!id.is_empty() &&
!name.is_empty()` survives replaced with `true`, and its `&&` survives
replaced with `||`. `set_property` stores an empty string as `None`, and the
key file of a source goes through `set_property` too. Thus the fields never
hold an empty string, and the guard never decides. Equivalent.

## `src/filters/external_editor.rs`

In `write_temp_file`, the match guard `e.kind() == io::ErrorKind::AlreadyExists`
survives replaced with `false`. Only a name collision reaches the guard with
that error. A name holds the process id, the time in nanoseconds and the
attempt number, and a test cannot set the clock. Out of reach for a test.
