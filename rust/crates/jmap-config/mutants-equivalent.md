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

Three mutants, all `Unviable` (none compile), no action needed:
- `probe_host`'s `&&` (line 178, the `if let Some(servers) = servers && let
  Some(first) = ...` let chain) replaced with `||`: `||` is not a supported
  operator in a let-chain condition at all, a hard compiler error, not a
  logic change to test against.
- `parse_target`'s body replaced with `Some(Default::default())`: `Target`
  has no `Default` impl.
- `<impl ObjectSubclass for JmapConfigLookup>::interfaces`'s body replaced
  with `vec![Default::default()]`: `InterfaceDecl` has no `Default` impl.

`new_result`'s `target.port != 0` (line 650) replaced with `==` survives
`cargo test` (2026-12-16). The branch decides whether the built
`EConfigLookupResult` queues an `Authentication` "port" property at all; a
test can only observe this by letting the result's `configure_source` vfunc
write it onto a real `ESource`, the same vfunc `tests/backend.rs`'s
`class_init_displaces_the_inherited_auto_configure` says "needs a real
`EConfigLookup` and a collection source bound to a page, so only a
functional test can do it". `jmap-functional`'s
`a_real_config_lookup_discovers_and_configures_an_oauth2_jmap_account`
reaches `configure_source` and does check the written port, but only
through the `servers` override, which always names the mock's own
ephemeral, non-zero port (`target.port != 0`, the `true` arm). The `false`
arm (`target.port == 0`, no explicit port) is the bare email-domain
fallback's own shape: it needs that fallback to reach a real server on the
*default* HTTPS port 443, which neither this crate's unit tests nor the
mock-backed functional test can set up (binding 443 needs a privileged
process, and the fallback's whole point is skipping the `servers`
override). Out of scope for this mutation-testing session; re-check if the
functional harness ever gains a way to bind a mock on 443 or to fake the
domain-fallback path end to end.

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
