<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Equivalent or out-of-scope mutants in `jmap-config`

## `src/defaults.rs`

`from_identity`'s body survives replaced with `Default::default()` only as
an `Unviable` mutant: `Account` has no `Default` impl, so it does not
compile. No action needed.

## `src/complete.rs`

`<impl std::error::Error for Incomplete>::source`'s body survives replaced
with `Some(Box::leak(Box::new(Default::default())))` only as an `Unviable`
mutant: the boxed value has no concrete type to default-construct, so it
does not compile. No action needed.

## `src/oauth2_service.rs`

Five mutants, all `Unviable` (none compile), no action needed:
- `<impl ObjectSubclass for Service>::interfaces`'s body replaced with
  `vec![Default::default()]`: `InterfaceDecl` has no `Default` impl.
- `Verifiers::redeem`'s body replaced with `Some(Zeroizing::new())`,
  `Some(Zeroizing::from_iter([String::new()]))`,
  `Some(Zeroizing::from_iter(["xyzzy".into()]))` or
  `Some(Zeroizing::from("xyzzy".into()))`: each is a type or arity mismatch
  against `Zeroizing<String>`.

## `src/config_lookup.rs`

Three mutants, all `Unviable` (none compile), no action needed (whole-file
run on 2026-12-21: 29 mutants, 26 caught, 3 unviable, 0 missed, 0 timeouts):
- `probe_host`'s `&&` (line 196, the `if let Some(servers) = servers && let
  Some(first) = ...` let chain) replaced with `||`: `||` is not a supported
  operator in a let-chain condition at all, a hard compiler error, not a
  logic change to test against.
- `parse_target`'s body replaced with `Some(Default::default())`: `Target`
  has no `Default` impl.
- `<impl Extension for ConfigLookup>::interfaces`'s body replaced with
  `vec![Default::default()]`: `InterfaceDecl` has no `Default` impl.

`new_result`'s `target.port != 0` mutant (formerly out of scope) is now
caught by `tests/config_lookup.rs`, which drives `add_password_result` and
`e_config_lookup_result_configure_source` on a real `EConfigLookup` and
`ESource` for both an explicit port and port `0`.

## `src/oauth2.rs`

`crates/jmap-config/src/oauth2.rs:427:5` (`ensure_registered`'s
`#[cfg(eds_oauth2_dynamic)]` arm): the body survives replaced with `()`,
reported MISSED rather than Unviable. Spurious for the same reason as
`jmap-mail/src/sasl.rs`'s `sasl_type`/`auth_type` entries: `eds_oauth2_dynamic`
needs `e_source_oauth2_client_get_type`, upstream `Since: 3.64`, unreleased,
so no EDS this project builds against today sets it. Confirmed with
`cargo build -p jmap-config -vv`: no `--cfg eds_oauth2_dynamic` reaches
rustc here. The `#[cfg(not(eds_oauth2_dynamic))]` arm a few lines above
(`register_static::<Extension>()`) is what every binary built today
actually runs, and its own mutant is caught. cargo-mutants enumerates
mutation sites from the source text without evaluating `#[cfg]`, so it
still generates a mutant for the inactive arm; since that code is not
compiled at all, the mutation changes nothing observable and the mutant
always reports MISSED, regardless of test coverage. Not fixable by a test
until an EDS exposing the marker symbol is the one being built against;
re-check then.

## `src/backend.rs`

`JmapConfigServiceBackend::detached`'s body survives replaced with
`Box::new(Default::default())` only as an `Unviable` mutant:
`JmapConfigServiceBackend` has no `Default` impl, so it does not compile.
No action needed.

## `src/registry_version.rs`

`ensure_registered` replaced with `()` survives. `read` and
`write_if_changed` call `setting_extension::ensure_registered` before they
use the type, and EDS fills a new extension from the keyfile of its source
when it creates it. Thus a late registration loses no value. The module
load calls it only so that the type exists early. No test can see the
difference.

## `src/wizard_ticks.rs`

`install` replaced with `()`, and `signal != 0` replaced with `==` in
`install`, survive `cargo test`. The hook acts only in the wizard of a
running Evolution. The GUI scenario `account-wizard-imap-smtp-lookup-too`
tests it: with `install` as a no-op, it fails at "after the lookup: these
rows have the wrong check state" (checked by hand on 2026-12-09).

The run on 2026-12-09 covered the source changes after 2026-10-19: 115
mutants, 95 caught, 9 unviable, 11 missed. New tests catch 8 of the 11.
The 3 above are left.
