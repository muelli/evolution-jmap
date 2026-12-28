<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Developing evolution-jmap

The add-on is written in Rust. Its structure is like
[evolution-ews](https://gitlab.gnome.org/GNOME/evolution-ews): Evolution Data
Server (EDS) loads backends for contacts and calendars, a Camel provider for
mail and a collection backend that makes one account from all three.
Evolution loads a module for the account setup and the JMAP-only pages.

## Build and test

[rust/rust-toolchain.toml](../rust/rust-toolchain.toml) sets the Rust version.
rustup installs it automatically. The JMAP crates need no system libraries:

```bash
cd rust && cargo test
```

The full build needs the development files of Evolution and EDS 3.56 or newer
(Ubuntu 26.04). [`ci/install-deps.sh`](../ci/install-deps.sh) installs them and
is the full list.

```bash
cmake -S . -B build -G Ninja
cmake --build build
ctest --test-dir build
```

`ci/checks.sh` runs all checks of a push: formatting, lints, REUSE, the
tests, the package checks and `cargo deny`. CI runs the same script.

The tests of the dialogs and the settings pages need a display. Without one,
they skip and report success. `ci/display-tests.sh` runs them under Xvfb, and
fails when one skips.

## Build the package

The build installs all modules as one Debian package:

```bash
cpack -G DEB --config build/CPackConfig.cmake -B build/package
sudo apt install ./build/package/evolution-jmap_*.deb
```

`dpkg-shlibdeps` finds the dependencies from the built objects. Thus the
package requires the Evolution and EDS versions that it was built against.
Evolution and EDS load the modules at run time, so build them against the
versions that they will run with. `ctest -R package-deb` builds the package
and checks its contents and control fields.

For distribution packagers: [PACKAGING.md](PACKAGING.md) tells what is ready
and what is still open.

## Use the mock server

`jmap-mockd` is a JMAP server that keeps its data in memory. Tests use it, and
you can use it to try the add-on without a real account:

```bash
cd rust && cargo run -p jmap-mock --bin jmap-mockd
curl -s http://127.0.0.1:8080/.well-known/jmap | jq .
```

To try each part in Evolution against the mock server:

- Address book: [manual-test-book-backend.md](manual-test-book-backend.md)
- Calendar: [manual-test-cal-backend.md](manual-test-cal-backend.md)
- Mail: [manual-test-mail-provider.md](manual-test-mail-provider.md)
- All three in one account: [manual-test-collection-backend.md](manual-test-collection-backend.md)
- JMAP-only pages: [manual-test-ui-features.md](manual-test-ui-features.md)

## Other tests

- [functional-tests.md](functional-tests.md): the built modules against a
  real EDS registry, without a display.
- [gui-scenario-tests.md](gui-scenario-tests.md): scripted runs of the real
  Evolution in a container.
- [manual-test-live-server.md](manual-test-live-server.md): the client
  against a real Stalwart server (`--features live-server`).
- [two-server-lab.md](two-server-lab.md): two Stalwart servers that send
  each other mail.
- [FUZZING.md](FUZZING.md): the fuzz targets.

## Code structure

```
rust/crates/
├── jmap-proto/                  JMAP types (serde), no I/O
├── jmap-client/                 blocking JMAP client, with server discovery
├── jmap-mock/                   the mock server
├── jmap-vcard/, jmap-ical/      vCard to JSContact, iCalendar to JSCalendar
├── sieve-rules/                 mail filter rules to Sieve and back
├── jmap-backend-core/           shared EDS and GObject code (evo-sys, eds-sys)
├── jmap-backend-book(-module)/  address book backend, with jmap-book-sync
├── jmap-backend-cal(-module)/   calendar backend, with jmap-cal-sync
├── jmap-mail(-sync)/            mail: the Camel store and transport
├── jmap-backend-collection(-module)/  one account for all three
├── jmap-config(-module)/        account setup, with OAuth 2.0
├── jmap-ui/                     out of office, server filters, send later,
│                                snooze, delegates
└── jmap-functional/             functional tests
```

[VCARD-MAPPING.md](VCARD-MAPPING.md) and [ICAL-MAPPING.md](ICAL-MAPPING.md)
describe the mappings. [eds-versions.md](eds-versions.md) tells which EDS
versions are supported.

## CI and releases

- The scripts in [`ci/`](../ci/) define the build. GitHub Actions and GitLab
  CI only call them, so a local run gives the same result as CI.
- A CI job builds twice in different paths and fails if the results are not
  the same (reproducible build).
- Each week, a CI job compares our vCard and iCalendar mapping with
  `vcard-rs`, `ical-rs` and libical (`ci/crosscheck.sh`). It does not stop
  a merge.
- Each release has `SHA256SUMS` and Sigstore provenance in the public Rekor
  log. See [verifying-artifacts.md](verifying-artifacts.md).
- `cargo deny` accepts only dependencies with a license that is compatible
  with AGPL-3.0-or-later.
  [REUSE](https://reuse.software/) records the license of each file.
- [SECURITY-AUDITS.md](SECURITY-AUDITS.md) lists the security audits and their
  fixes.
