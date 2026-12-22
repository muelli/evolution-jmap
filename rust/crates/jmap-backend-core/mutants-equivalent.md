<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Equivalent or out-of-scope mutants in `jmap-backend-core`

## `src/cancel.rs`

`CancelBridge::drop`'s guard, `self.handler == 0 || self.cancellable.is_null()`,
survives as `&&` in place of `||`. Every reachable state already behaves the
same under either operator: `CancelBridge::new` sets `handler` to `0` exactly
when `cancellable` is NULL or was already cancelled at connect time (GIO
invokes the callback synchronously and hands back no handler), so the two
conditions are never independently true. And `g_cancellable_disconnect`
itself is documented to do nothing when either argument is the one the guard
would have skipped on ("If cancellable is NULL or handler_id is 0 this
function does nothing", `Gio-2.0.gir`, `gio/gcancellable.c:616`). So calling
it unconditionally under the `&&` mutant is a safe no-op in every case the
`||` guard would have skipped, and skips it in exactly the same cases
otherwise. No test can distinguish the two without observing GIO's own
internal no-op, which is not this crate's contract to pin.

## `src/mime.rs`

`<impl Drop for Unwritable>::drop` survives replaced with `()` in the plain
test run. Under the mutant, the unit test `a_failure_nobody_reports_frees_its_error`
leaks its `GError`. The plain run has no leak checker, but the weekly leak
check (`ci/leak-check.sh`) reports the leak: 33 bytes in 2 allocations.

`write_message` is an `unsafe fn`, so cargo-mutants does not mutate it. By hand,
`written >= 0` changed to `written > 0` survives. Camel writes at least the
`MIME-Version` header for each message, so a write that succeeds never gives 0.

## `src/oauth2.rs`

`credentials_source` is an `unsafe fn`, so cargo-mutants does not mutate it. By
hand, `parent.is_none_or(|parent| parent.is_empty())` changed to
`parent.is_none()` survives. `take_string` gives `None` for an empty string, so
the second test is never true.

`access_token` is an `unsafe fn` too. By hand, two mutants survive. Without
`ok == GFALSE` in the failure test, only `token.is_null()` decides: EDS sets no
token when it fails, so the result is the same. Without `g_free(token)`, the
token leaks. The plain run has no leak checker, but the weekly leak check
(`ci/leak-check.sh`) runs the tests that get a token.

`credentials_provider` replaced with NULL survives in the plain run. The test
that catches it, `a_child_of_a_collection_uses_the_token_of_the_collection`,
needs a session bus and runs in the functional job.

`!error.is_null()` without the `!`, in the same function, survives. It then does
not free the `GError` of a registry that cannot start. The process does this at
most one time.

`10 * 60` changed to `10 + 60` in `TOKEN_FETCH_LONGEST` survives. A test that
names the number would only copy the constant.

## `src/invoke.rs` and `src/session_news.rs`

All code here is `unsafe fn`, so cargo-mutants does not mutate it. By hand,
three mutants survive.

`queue_in` without `g_source_unref` leaks the source. The plain run has no leak
checker, but the weekly leak check (`ci/leak-check.sh`) runs the test.

`notice` without `g_error_free` leaks the error of a refused request. Only a
test with a real registry gets there, and the leak check does not run it.

`notice` without the `source.is_null()` test gives the same result:
`e_source_get_parent` gives NULL for a NULL source, after a GLib critical.

## `src/logging.rs`

`init` and `install` both survive replaced with `()`. Neither can be pinned
by a test in this crate's own test binary: `tracing` allows exactly one
global dispatcher per process, and several other files in this crate
(`connect.rs`, `resolver.rs`, `source.rs`, `trampoline.rs`) call
`evolution_jmap_tracing_capture::capture`, which claims that one slot for
itself on its first use so every test can get its own scoped capture
afterward. By the time any test here could check whether `install`'s
`try_init()` call actually ran, the slot is already taken, by
`jmap-tracing-capture`'s router if nothing else, regardless of whether
`install` itself ran or was skipped. Telling the two apart needs a fresh
process with no capture call ahead of it, which is what a module's real
entry point gives it and a shared test binary cannot.

`FieldsInMessage::on_event` (`src/logging.rs`) survives with
`fields.others.is_empty() || fields.others.len() >= MAX_FIELDS` changed to
`&&`. The second test is never true: a `tracing` event has at most 32 fields,
so `others` has fewer than `MAX_FIELDS`. With `&&`, an event with no other
field goes through the rewrite, and the rewrite gives the same message. Only
an event with `message = Empty` changes: it then gets an empty message. No
code in this workspace logs such an event.

## `src/weak.rs`

`<impl Drop for WeakBackend>::drop` survives replaced with `()`. The body
calls `g_weak_ref_clear`, which GLib's own documentation requires: a
`GWeakRef` registers its own address with the object it watches, and that
registration is only removed by `g_weak_ref_clear` (or by setting a new
target). Skipping it under the mutant does not stop the struct's `Box` from
being freed when `WeakBackend` is dropped (Rust's drop glue still runs on
the field after the empty `drop` body returns), so the object is left
pointing at memory that is already gone: if it is later disposed, GLib
writes into that freed allocation. No test in this crate can observe the
difference without actually exercising that write, which only shows up
under a sanitizer or leak checker (`ci/checks.sh` has none) or as
UB-dependent heap corruption that may or may not crash a given run. Pinning
this needs memory instrumentation this project does not have, not a
better test of this file's logic.

## `src/subclass.rs`

`ObjectSubclass::interfaces`'s default body survives replaced with `vec![]`.
The default already is `Vec::new()`, which `vec![]` builds too: the two
expressions construct the same empty `Vec`. No test can tell them apart
because there is nothing to tell apart.

`ObjectSubclass::class_init_types`'s default body survives replaced with
`vec![]` and with `vec![Default::default()]` (a one-element vec holding a
`GType` of 0). The default is `Vec::new()`, so the first is the same
equivalence as `interfaces` above. The second differs in value but not in
effect: `register`'s doc comment states the contract this type exists
under, "the list is the accessors' *effect*, not their values", and
`register` itself only ever binds the call to `_class_init_types`, an
underscore-prefixed binding it never reads. A type that needs a real
dependency registered overrides this method to call the dependency's own
`register_static` for the side effect (`Declaring` in this file's tests);
the default is only reached by a type with no such dependency, for which
one dummy `GType` in an otherwise-unread vec changes nothing observable.

`register` is an `unsafe fn`, so cargo-mutants does not mutate it. A hand
mutant that always takes the `GTypeModule` call survives, in the interface loop
or for the type. GLib 2.88 makes the static call itself for a NULL module
(`gtypemodule.c` lines 391 and 480), so both forms register the same type.

## `src/extension.rs`

`Extension::interfaces`'s default body survives replaced with `vec![]`. The
default already is `Vec::new()`, which `vec![]` builds too: the two
expressions construct the same empty `Vec`. Same equivalence as
`ObjectSubclass::interfaces` in `src/subclass.rs`, above.

## `src/i18n.rs`

Three mutants in `placeholder` time out rather than fail cleanly: the whole
body replaced with `Some((1, 0))`, `end += 1` replaced with `end *= 1`, and
`end + 2` replaced with `end - 2`. Each makes `substitute`'s loop advance
`rest` by zero bytes (or not at all) on every pass over a `%`, so the scan
over the template never terminates. `cargo-mutants` reports these as
`TIMEOUT`, not `MISSED`: the mutant does not pass silently, the test run is
killed because the behaviour diverged so badly it hung. No action needed
beyond this note; the two other `placeholder` mutants the same run first
found (`||` turned into `&&`, and `end + 2` turned into `end * 2`) were real
gaps and are now caught by
`jmap-backend-core::i18n::tests::digits_without_a_dollar_s_suffix_are_not_a_placeholder`
and `a_valid_placeholder_gives_its_position_and_byte_length`.

`N_`'s body survives replaced with `Box::leak(Box::new(Default::default()))`
only as an `Unviable` mutant: `&CStr` has no `Default`, so it does not
compile. No action needed.

## `src/secret_store.rs`

All six cargo-mutants mutants survive a plain `cargo test`: every test in
`tests/secret_store.rs` is `#[ignore]`d, because it needs `dbus-run-session`
and `gnome-keyring-daemon`. Run the file with `-- --include-ignored`, as the
`functional-secret-store-lock` CTest does, and all six are caught.

By hand, the `path != NO_SUCH_OBJECT` filter in `default_alias_path` survives
when removed. The Secret Service answers `/` for an alias with no collection,
and it has no `Collection` object at `/`. Thus the `Get` call fails and gives
the same `None`.

## `src/api_token.rs`

`source_uses_api_token` survives with its `e_source_authentication_get_type()`
call removed (a hand mutant: cargo-mutants skips an `unsafe fn`). The call is
insurance only. The contract asks for a valid `ESource`, and `ESource`'s class
init registers every built-in extension type, `ESourceAuthentication` too
(EDS 3.52 `e-source.c`, "Register built-in ESourceExtension types"). So the
type is always registered before the call, and no test can see a difference.

## `src/marshal.rs`

All functions in this file are `unsafe fn`, so cargo-mutants makes no
mutants here. These three hand mutants survive and are equivalent.

`checked_borrow` and `checked_borrow_ptr` survive with the NULL check
removed. `g_type_check_instance_is_a` returns FALSE for a NULL instance
and logs nothing (GLib 2.80, checked with `G_DEBUG=fatal-criticals`), so
the type check gives the same `None`. `checked_borrow_ptr_or` is different:
its NULL check gives `Ok(None)`, not the error, and a test pins that.

`take_string` survives with its `g_free` removed. The mutant only leaks the
string. As for `src/mime.rs`, no test can see a leak without memory
instrumentation, and this project has none.

## `src/setting_extension.rs`

`<impl SettingValue for bool>::new_cell` and `<impl SettingValue for
i64>::new_cell` both survive replaced with `Default::default()`. The bodies
build `AtomicBool::new(false)` and `AtomicI64::new(0)`; the standard
library's `Default` impls for both types are defined as exactly those same
calls (`AtomicBool::default` returns `Self::new(false)`, `AtomicI64::default`
returns `Self::new(0)`). The two expressions construct the identical value,
so no test can tell them apart.

## `src/rebase.rs`

`ensure_registered` (the `rebase`-specific wrapper, not the generic
`setting_extension::ensure_registered`) survives replaced with `()`. This is
not equivalent, and not safe to test without more care, so it stays open
rather than getting a rushed test.

`rebase_urls` and `write` in this file call `setting_extension::read`/`write`,
which call the generic `ensure_registered::<RebaseUrls>()` themselves, so
every test here registers the type through that path regardless of the
mutant. Only one production call site depends on the wrapper directly:
`jmap-backend-collection/src/mail_child.rs` calls
`rebase::ensure_registered()`, then reads `[JMAP Rebase]` straight off the
account's collection source with `extension_if_present`, with no prior
`read`/`write` of `RebaseUrls` guaranteed earlier in the process.
`extension_if_present`'s `e_source_has_extension` guard checks the keyfile
group by name, not the GType, so it still finds the group on an account
loaded from disk with no registration at all. What a GType-unaware
`e_source_get_extension` then hands back for that group, and what the
following `.cast::<T>()` does with it, needs checking against EDS's own
`source_find_extension_classes_rec` behaviour before any test asserts on it:
getting that wrong risks a flaky or misleading test. A real, hermetic
reproduction also needs its own test binary (a fresh process), since GType
registration is global and other tests in this crate's own binary already
register `RebaseUrls` by the time any single test here would observe the
gap. Needs a dedicated session, not a one-file mutation-testing pass.

## `src/push.rs`

`spawn_pump` with `!` deleted from `while !cancel.is_cancelled()` shows as a
timeout, not as a miss. Ten unit tests fail on it. The timeout comes from
`stop_returns_after_the_subscription_is_closed`: its pump thread starts after
`stop` cancels, then loops for ever, and `stop` waits for it with no limit.

## Run on the code changed after `bcdbea17` (2026-12-09)

`cargo mutants -p jmap-backend-core --in-diff` on the source changes after
`bcdbea17`: 160 mutants. The first run missed 25. New tests catch 16 of them.
These 9 stay, and they are equivalent or out of reach:

`FieldsInMessage::on_event` (`src/logging.rs`) survives with
`fields.others.is_empty() || fields.others.len() >= MAX_FIELDS` changed to
`&&`. An event with a message and no other field then goes through the
rewrite. The rewrite copies the message text and adds no field, so journald
gets the same fields. The second condition is never true: a `tracing` macro
takes at most 32 fields, and the message is one of them. Only a message field
that is declared `Empty` gives a different result, an empty message. No code
in this repository declares a message that way.

`own_path` (`src/module_file.rs`) survives with
`found == 0 || info.dli_fname.is_null()` changed to `&&`. When `dladdr` fails,
`info` keeps its zero value, so `dli_fname` is NULL and both forms return
`None`. A `dladdr` that succeeds always sets `dli_fname`, so no test can reach
the other case.

`signal` (`src/stall.rs`) survives with `SIGRTMIN() + 5` changed to
`SIGRTMIN() - 5`, which is `SIGIO`. A test process does not use `SIGIO`, so
the watchdog works the same. The number must only be free in Evolution. A test
that names the number would only copy the constant.

`run_watcher` (`src/stall.rs`) survives with five changes to its timing checks.
None changes what a user or a test sees:

- `limit + interval` changed to `limit - interval`: the watcher asks for a
  sample one interval earlier. A stall over the limit gets its stack in both
  forms. A pause just under the limit then gets a sample that the beat drops.
  A test for that depends on thread timing within one interval.
- `count + 1` in `shared.sampled.load(..) == count + 1` changed to
  `count - 1` or `count * 1`: this check stops a second sample request in one
  stall. The `SAMPLE` handshake also stops it: the watcher can
  only move `SAMPLE` from `IDLE` to `REQUESTED`, and `SAMPLE` stays `TAKEN`
  until the next beat takes the frames. So the second request fails at the
  compare-exchange.
- In the wait for the handler, `&&` changed to `||`: the watcher then waits
  the full `SAMPLE_WAIT` after each sample. A handler that never runs would
  hold the watcher. The handler runs at once in each test, and a thread that
  blocks the signal does not occur here.
- In the same wait, `<` changed to `<=`: the difference is one instant at the
  deadline.

`beat` (`src/stall.rs`) is an `unsafe extern "C" fn`, so cargo-mutants does not
mutate it. By hand, `blocked > shared.limit` changed to `>=` survives: the
difference is one nanosecond at the limit.

`<impl SettingValue for String>::new_cell` (`src/setting_extension.rs`)
survives replaced with `Mutex::new("xyzzy".into())`. EDS overwrites the value
when it makes the extension: for each setting with no key in the `.source`
file, it sets the default of the pspec, NULL (EDS `e-source.c`,
`source_load_from_key_file`). A NULL string reads as an empty string, so
`a_new_extension_holds_the_default` passes with either value.

`PushRefresh::spawn_pump` (`src/push.rs`) with `while !cancel.is_cancelled()`
changed to `while cancel.is_cancelled()` is a `TIMEOUT`, not a miss: 14 tests
fail, and one waits for a refresh that never comes.
