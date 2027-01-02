<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Changelog

All notable changes to the `jmap-mock` crate are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed
- `ContactCard/get`, `ContactCard/query`, and `ContactCard/set` now enforce
  shared address book read and write rights for foreign callers, and
  `CalendarEvent/set` updates now also check write rights on target calendars.
- On `listed_only_when_shared` accounts (`jmap-mockd --share-later`), item
  reads and writes from non-owner callers follow the shared collection rights
  and return `accountNotFound` once no collection is shared.
- `jmap-mockd --bearer-identity` now looks up principals across all seeded
  accounts, not only the default account.

## [0.9.1] - 2026-12-31

### Added
- `ServerState::drops_per_user_overrides`: an update that changes only per-user
  properties of an occurrence is answered with `updated` and not stored, as on
  Stalwart 1.3.2.
- `MockServerBuilder::event_get_omits_foreign_ids`: `CalendarEvent/get` leaves
  an id that no event can have out of the whole answer, as Stalwart does.
- `MockServerBuilder::event_get_finds_uids`: `CalendarEvent/get` for the `uid` of
  an event gives that event under its own id, as Cyrus does.
- `ServerState::fail_next_submission_update` makes the `onSuccessUpdateEmail` of
  the next accepted submission fail, with a `SubmissionUpdateFault`.
- `MockServerBuilder::proxy_size_upload` and `ServerState::proxy_size_upload`: a
  larger upload gets HTTP 413 with no problem details, as from a reverse proxy.
- `ServerState::refused_recipients`: a submission to these addresses is created,
  and its `deliveryStatus` has `delivered: "no"` for them, as on Stalwart.
- `MockServerBuilder::submission_checks_mail_from` and the `jmap-mockd` option
  `--submission-checks-mail-from`: `EmailSubmission/set` refuses an envelope
  `mailFrom` that is not the address of the identity, as Stalwart does.
- `MockServerBuilder::reject_mail_from` and the `jmap-mockd` option
  `--reject-mail-from`: `EmailSubmission/set` refuses every envelope sender as
  `forbiddenMailFrom` with the given SMTP reply.

### Changed
- `ServerState::calendar_event_patch_needs_parents` also makes `CalendarEvent/set`
  refuse an update that leaves a path in an override below a member that the
  series does not have, as Stalwart does.
- An `Email/set` update that changes nothing gives no new state and no entry in
  `Email/changes`, as Stalwart does.
- `EmailSubmission/set` with `onSuccessUpdateEmail` also gives the answer of the
  implicit `Email/set`, as RFC 8621 section 7.5 states.
- `MockServerBuilder::query_page_size` also caps each `Principal/query` page,
  and the capped page reports its `limit`, as RFC 8620 section 5.5 states.
  `query_hides_limit` applies to it too.
- The crate needs `tiny_http` 0.12.2, which fixes RUSTSEC-2026-0729 and
  RUSTSEC-2026-0730.
- `Calendar/set` and `AddressBook/set` refuse the destroy of a collection whose
  `myRights` has no `mayDelete`, with `forbidden`.
- `SieveScript/set` changes the active script only when each create, update and
  destroy of the request succeeds, as RFC 9661 section 2.4 states.

### Fixed
- `Email/query` no longer finds an email of exactly `maxSize`, as RFC 8621
  section 4.4.1 states.
- `CalendarEvent/set` refuses an update that leaves the event in no calendar or
  in an unknown one.

## [0.9.0] - 2026-12-22

### Changed
- First release on crates.io. From this release on, the crate gets its version
  numbers independently of the evolution-jmap plugin.
- The package contains the license text.
- `examples/client_smoke.rs` sends a plain HTTP request and checks the mock state
  with `MockServer::with_account`. It no longer uses `evolution-jmap-client`.
- The crate description, the README, and the crate documentation say what the
  crate is for, show how to use it from Rust and from `jmap-mockd`, and give the
  seed file format. Every public item has documentation. The README examples
  run as doctests.
- `ServerState`, `AccountState`, `RecordedSubmission`,
  `RecordedSchedulingMessage`, `Change`, `EmailSeed`, `HostileScenario`,
  `ChangeKind`, `HoldPoint`, and `WebSocketUpgradeFault` are `#[non_exhaustive]`,
  so later releases can add fields and variants without a breaking change.
- `jmap-mockd` reads its options with clap. `-h` describes each option in
  groups, and `--help` also describes each scenario of `--hostile`. A wrong
  argument prints the error and a hint to run `--help`, not the whole list of
  options. `--calls-in-request` and `--no-calls-in-request` (and the same pairs
  for `--size-request` and `--size-upload`) can no longer be given together.
- `jmap-mockd` needs the new `cli` feature, which is on by default. A user of
  the library with `default-features = false` does not build clap.

### Added
- `jmap-mockd --completions SHELL` prints a completion script for bash, zsh,
  fish, elvish, or PowerShell, and `jmap-mockd --version` prints the version.
- `HostileScenario::ALL` lists every scenario.
- `MockServerBuilder::event_ical_only_when_named` leaves the `iCalendar` member
  of each event out of a `CalendarEvent/get` that names no properties, as
  Stalwart does.
- `MockServerBuilder::created_collections_not_shareable` gives each new
  `AddressBook` and `Calendar` every owner right in `myRights` except `mayShare`.

## [0.8.2-rc.2] - 2026-12-16

### Changed
- The crate is now called `jmap-mock`. It was `evolution-jmap-mock`.
- The license is now AGPL-3.0-or-later. It was GPL-3.0-or-later.
- The crate no longer depends on `evolution-jmap-ical` and `evolution-jmap-vcard`,
  and the `parse` feature is removed. `vcard_parser()`, `ical_parser()` and
  `itip_writer()` on `MockServerBuilder` give the mock the converters for
  `ContactCard/parse`, `CalendarEvent/parse` and the iTIP text of scheduling
  messages. Without a converter, a parse method answers `unknownMethod` and
  `CalendarEvent/set` records no scheduling message.
- The `evolution-jmap-client` dev-dependency has no `version`, so `cargo
  package` drops it; crates.io needs every dependency published, and this one
  is not. The tests that use it are excluded from the published package.

## [0.8.2-rc.1] - 2026-12-13

### Added
- One-shot fault knobs: `fail_next_method_with_status()` on `MockServerBuilder`
  and `MockServer` answers one matching API call (for example `Email/copy`) with
  a non-2xx HTTP status such as `401` or `503`, and
  `fail_next_email_set_update()` and `fail_next_email_set_destroy()` on
  `MockServer` answer one `Email/set` update or destroy of a named id with a
  custom `SetError`.

## [0.8.1-rc.3] - 2026-12-05

### Added
- `Mailbox/query` (RFC 8621 Section 2.3) without a filter or sort.
  `Mailbox/get` refuses more ids than `maxObjectsInGet` with
  `requestTooLarge`. `mailbox_get_refuses_all_over_limit()` (and
  `jmap-mockd --mailbox-get-refuses-all-over-limit`) also refuses `ids: null`
  when the account has more mailboxes than that, as Stalwart does.
- `jmap-mockd --delay-method METHOD:MS` holds each `/jmap` request that
  calls `METHOD` for `MS` milliseconds before the server runs it. A GUI
  scenario uses it to keep a save in flight.
- `jmap-mockd --websocket` serves the RFC 8887 `/jmap/ws` endpoint and
  advertises it in the session. `--websocket-idle-limit SECONDS` also closes
  a WebSocket connection that sends no frame for that time, as the idle
  limit of a real server does.
- `Email/copy` (RFC 8621 Section 4.7) copies messages and their blobs
  between accounts. `refuse_email_copy()` refuses the call, and
  `email_copy_already_exists()` answers each item with `alreadyExists`.

## [0.8.1-rc.2] - 2026-12-04

### Added
- WebSocket fault and load hooks: `WebSocketUpgradeFault` with
  `websocket_upgrade_fault()` and `websocket_request_delay()` on
  `MockServerBuilder`; `set_websocket_upgrade_fault()`,
  `websocket_upgrade_attempts()`, `blackhole_websocket_connections()`,
  `drop_next_websocket_after_dispatch()`, `set_websocket_request_delay()`,
  `set_max_concurrent_requests()` and
  `peak_concurrent_websocket_requests()` on `MockServer`. (`28c9f7a7`)
- `WebSocketUpgradeFault::CloseBeforeResponse`: the server closes the
  connection before it answers the upgrade request. (`c9022a0a`)

## [0.8.1-rc.1] - 2026-12-02

### Added
- `MockServer::hold_next_method()` and `hold_next_method_at()`: hold the
  next call of one method until the test releases it, for race tests.
  (`713e2203`)
- `refuse_blob_copy()`, `blob_copy_not_copied()` and
  `reject_email_import()` on `MockServerBuilder`, and
  `MockServer::request_bytes_received()`: test a cross-account copy and its
  fallback, and count the bytes that a client uploads. (`9f78faa7`)
- RFC 8887 WebSocket endpoint with push: `with_websocket()`,
  `with_websocket_supports_push()` and `refuse_websocket_upgrade()` on
  `MockServerBuilder`, and counters and fault hooks for the connections on
  `MockServer`. (`993968d4`, `1969567b`)

## [0.8.0] - 2026-12-01

### Added
- `jmap-mockd --oauth2` approves a sign-in at once: `/oauth/authorize`
  redirects with a code and the `state` of the request, and the token
  response has a refresh token. Thus the EDS sign-in window completes
  with no user. (`424edf83`)
- `--seed-scale` with `--scale-mails`, `--scale-mailboxes`,
  `--scale-contacts` and `--scale-events` in `jmap-mockd`, and
  `MockServerBuilder::scale_seed()` and `with_scale_seed()`: seed the default
  account with many objects. (`f75d6d85`)
- Hostile knobs `colliding_account_object_ids()`,
  `failing_advertised_capability()`, `failing_capability()` and
  `invalid_utf8()` (also `invalid_utf8_method_response()` and
  `invalid_utf8_eventsource()`) on `MockServerBuilder`. (`e794fb0c`)
- `--mailbox-get-omits-unnamed-share-with` and
  `MockServerBuilder::mailbox_get_omits_unnamed_share_with()`: omit
  `shareWith` from `Mailbox/get` unless a caller names it in
  `properties`, matching a real server's quirk. (`6027de11`)
- RFC 9610 contact query filter properties and sort. (`0230cb2b`)
- RFC 9670 principals filter properties, `Principal/set`, `ShareNotification/set`
  and sort; `currentUserPrincipalId` in the capability; the account owner is
  rejected in a collection's `shareWith`. (`8b778745`)
- draft-ietf-jmap-calendars-33 filter properties, `calendarAddressInUse`,
  `start` sort, notification `changes` and `created` sort. (`20253c6c`)
- RFC 9661 Sieve conformance: server-assigned script names, name validation,
  activation mutual exclusion, case-insensitive name filter, multi-property
  sort; `AddressBook` cascade delete and `addressBookHasContents`. (`3796bee5`)
- RFC 8984 JSCalendar validation on `CalendarEvent/set` create. (`49db6732`)
- `EmailSeed::raw_source` and `rawSourceBase64` in the `--seed` JSON for a
  verbatim message/rfc822 blob. (`1bd73c5c`)
- Faults `email_update_always_not_found` (`f5c92f45`) and
  `calendar_destroy_rejects_remove_contents` (`3f7ecb06`).
- Configurable advertised `maxConcurrentRequests` and `maxConcurrentUpload`
  limits. (`2544d5cc`)
- The default seed has `bob@example.com` and `carol@example.com` as
  principals. (`9d56210b`)
- `EmailSeed::html_body` and `bodyIsHtml` in the `--seed` JSON, so a seeded
  message can carry an HTML body instead of always `text/plain`. (`208b0b74`)
- Publication metadata in `Cargo.toml`: repository, readme, documentation URL,
  keywords, and categories.
- Crate `README.md` with mode overview and `jmap-mockd` usage from shell and Python.
- `examples/client_smoke.rs` with a minimal `evolution-jmap-client` smoke test against
  a `MockServer` instance.
- `ci/package-check.sh` to verify `cargo package`, unpacked tarball build and tests,
  and rustdoc with warnings denied.
- `MockServer::builder().contact_create_omits_uid()` and `jmap-mockd
  --contact-create-omits-uid`: leave `ContactCard/set`'s `uid` unset on a create
  that omits it, modelling a real server found not to assign one.
- Principal and delegation support: `Principal/get` across shared accounts,
  `--disable-principal-query` (and `MockServerBuilder::disable_principal_query`)
  matching Stalwart directory policy, `shareWith` with `mayReadFreeBusy` visibility
  rules on calendars and address books, and `Principal/getAvailability`.
- Hostile server scenarios via `jmap-mockd --hostile <scenario>` and
  `MockServerBuilder::hostile`: `oversized-response`, `deep-json`,
  `numbers-out-of-range`, `dangerous-ids`, `blob-size-mismatch`,
  `session-urls-file`, `session-urls-other-origin`, `redirect-other-origin`,
  `wrong-method-call-id`, `duplicate-method-call-id`, `out-of-order-responses`,
  `replayed-response`, `state-backwards`, and `eventsource-unknown`. (`b67c05d6`)
- Earlier, narrower hostile flags, each a single fault rather than a named
  scenario: `--well-known-redirect-to` (`8804d6b0`), `--changes-never-terminates`
  (`4e76e8e6`), `--advertise-origin` (`70cedc1d`), `--email-get-includes-
  unrequested` and `--query-never-terminates` (`2581e459`), `--shared-account-
  name-copies-user` (`d845d749`), `--contact-photo-uses-file-uri` (`e205cd14`),
  and `--calendar-event-link-uses-file-uri` (`46dfa405`).
- `--sieve-validate-long-error` to model a server that rejects an oversized
  Sieve script on `SieveScript/validate` for test coverage. (`164d97e3`)
- Opt-in `Task` and `TaskList` methods, and `--sieve-vacation-script` to seed a
  vacation responder script. (`855cc44c`)
- Sieve realism modes: `--no-sieve`, `--sieve-extensions`, `--snooze-extension`,
  `--no-size-upload`, and `--without-primary-accounts`. (`56085ba6`)
- Shared account mode and collection-level share rights checks for
  `Calendar`/`AddressBook` methods. (`bfc68a06`)
- Shared-mail rights checks for `Email` methods. (`54a33b97`)
- `ContactCard` group member support (`contacts/create`, `addressbookIds`
  membership). (`ef282762`)
- Contact photos with a `data:` URI are now served back as a `blobId`, like a
  real server. (`9244847d`)

### Fixed
- `ContactCard/query` now honors a `uid` filter; previously every card
  matched regardless of the filter, so a group with more than one other
  member resolved every member to the same wrong id. (`8d2db27f`)
- `query_hides_limit` now also hides the limit of an `Email/query` page, not
  only contact and calendar event queries. (`f0aef04e`)
- Sieve statement checks no longer reject an unrecognized but
  well-formed statement. (`064dae1f`)
- `SieveScript/set` no longer rejects an unknown blob id outright, matching a
  real server's tolerance. (`98e18eab`)

## [0.5.0] - 2026-10-24

### Added
- Optional `parse` feature to gate `ContactCard/parse` and `CalendarEvent/parse`
  behavior.
- `jmap-mockd` support for machine-readable startup output with `--port 0`.
- `jmap-mockd --seed <path>` JSON fixture loading for accounts, mailboxes, emails,
  contacts, and calendar events.
- Grouped hostile mode controls through a public `Faults` API.
