# Roadmap

Goal: a secure, easy-to-use and natively integrated way to use JMAP from GNOME
Evolution for mail, contacts and calendars. The structure of the project is
like evolution-ews. The code is in Rust. Development is test-first against the
mock server in the repository (`jmap-mockd`).

## Where it stands

v0.8.1 was released on 2026-12-05. v0.8.2-rc1, the first release candidate
for 0.8.2, was released on 2026-12-13, v0.8.2-rc2 on 2026-12-16, v0.8.2-rc3 on 2026-12-22,
v0.8.2-rc4 on 2026-12-24 and v0.8.2-rc5 on 2026-12-26. Mail, contacts, calendars and the
collection account work end to end in Evolution against real JMAP servers.
This includes OAuth 2.0 sign-in, JMAP Push and server-side free/busy in the
meeting scheduler. It also includes the creation and deletion of calendars and
address books from the own dialogs of Evolution. `NEWS.md` lists the changes
in each release.

## Next

This list shows the rough order. No item is a commitment.

- **Junk mail**: "Mark as Junk" moves the message into the Junk folder of the
  server, and "Not Junk" moves it back.
- **Sender addresses**: Evolution asks which identity to use when none covers
  the `From` address. The identities of the server become aliases of the
  account.
- **Offline changes**: a change that the server refuses stays on the computer,
  and Evolution shows the reason.
- **Flatpak**: an extension for the Evolution from Flathub, with translations
  and with the certificate authorities of the computer.
- **Version 1.0**: more tests by users, and all automatic checks green for
  some weeks.
- **Upstream work**: JMAP features as a part of Evolution itself
  (GNOME/evolution#411, #374), and a named `CamelSasl` for providers that
  support only OAuth (GNOME/evolution#3382).
- **Newer Evolution and EDS**: Ubuntu 26.04 with EDS 3.56 is the oldest
  supported system. Automatic checks also use the version of Fedora and the
  development version of GNOME.

## Contributing

`ci/checks.sh` is the single definition of green. It runs these checks:

- REUSE lint
- rustfmt
- clippy with warnings denied
- the test suite

The functional suite in `cmake/Functional.cmake` drives real EDS factories
headlessly. Crates that need EDS headers are not default workspace members.
A plain `cargo test` therefore works without the headers.
