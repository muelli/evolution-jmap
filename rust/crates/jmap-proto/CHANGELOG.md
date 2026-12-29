<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Changelog

All notable changes to the `jmap-proto` crate will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.1] - 2026-12-29

### Added
- `GetResponse::invalid` and `InvalidObject`: a client can keep the good objects
  of a `Foo/get` answer when one object does not parse or has no `id`. Serde
  skips the field.
- `GetResponse<T>` deserializes for each `T: Deserialize`; `T: Default` is
  no longer needed.

### Changed
- The crate description, the README, and the crate documentation say what the
  crate is for. The example reads emails from a server answer.

### Fixed
- The tests build and pass with any set of features, also without the default
  features.

## [0.9.0] - 2026-12-22

### Changed
- First release on crates.io. From this release on, the crate gets its version
  numbers independently of the evolution-jmap plugin.
- The crate is now called `jmap-proto`. It was `evolution-jmap-proto`.
- The license is now AGPL-3.0-or-later. It was GPL-3.0-or-later.
- The package contains the license text.

## [0.8.1] - 2026-12-05

### Changed
- `/parse` uses one generic shape: `methods::ParseRequest` and `methods::ParseResponse<T>`. `ContactCardParseRequest` and `CalendarEventParseRequest` are now aliases of `ParseRequest`, and `ContactCardParseResponse`, `CalendarEventParseResponse` and `EmailParseResponse` are aliases of `ParseResponse<T>`. The wire format does not change. Breaking: the two request aliases are one type, so a trait cannot have a separate implementation for each, and `Debug` output shows `ParseRequest` or `ParseResponse`.

## [0.6.0] - 2026-10-30

### Added
- `Media.blob_id: Option<Id>` and an optional `Media.uri` per RFC 9610 §2, so a contact photo returned as a blob reference round-trips.
- draft-33 calendars capability fields (updated from draft-32).
- A documented stability policy: types tied to a published RFC follow normal semantic versioning, but types tied to an active IETF draft (`filenode`, `metadata`, `RefPlusCapability`, the mail-sharing types, and everything behind the `calendars` feature) can still break in a minor version bump, because the draft itself keeps moving.

### Changed
- Aligned `ContactCard`, `CardGroup`, `AddressBook` and their sub-types more closely with RFC 9553 and RFC 9610.

### Fixed
- A JSContact integer preference (`listAs`, a language preference, or an `Anniversary` preference) above `u32::MAX`, or a negative language preference, is now rejected instead of silently wrapping into a small value.

## [0.5.0] - 2026-10-10

### Added
- Comprehensive crate `README.md` with protocol specification overview, feature flags, MSRV, scope, and missing doc gap tracking.
- Minimal working example doctest on `jmap_proto` module root and integration test suite `tests/readme.rs`.
- Package metadata: repository URL, readme reference, keywords, categories, and cargo package verification.

### Changed
- Refined Quota wire type names to match RFC 9425 specification.
- Accepted nullable `newState` on `Foo/set` responses for servers that return null when state does not advance (e.g. Fastmail).
- Trimmed scheduling messages on `CalendarEvent/set` when `hideAttendees` is set.
- Stamped `isOrigin` on `CalendarEvent/get` responses.

## [0.4.0] - 2026-09-11

### Added
- Property-based testing via proptest and hostile fuzzing across all protocol serialization and deserialization boundaries.
- Fluent builder methods and ergonomic constructors across request, response, and entity types.
- Payload-driven protocol conformance testing against RFC test matrices.
- Hardened `#![forbid(unsafe_code)]` enforcement across the entire crate.

## [0.3.0] - 2026-08-19

### Added
- RFC 9670 JMAP Sharing types: `Principal`, `ShareNotification`, and availability calculation.
- RFC 9404 JMAP Blob Management: `Blob/get` and `Blob/upload` models.
- RFC 9425 JMAP for Quotas: `Quota` and `Quota/query` filter models.
- RFC 9661 JMAP for Sieve Scripts: `SieveScript` and validation types.
- RFC 8887 JMAP Subprotocol for WebSocket: frames and push enablement.
- RFC 9749 JMAP Web Push VAPID types.
- Draft extension models: `FileNode` (draft-ietf-jmap-filenode), `RefPlus` (draft-ietf-jmap-refplus), `Metadata` (draft-ietf-jmap-metadata), and `MailShare` (draft-ietf-jmap-mail-sharing).

## [0.2.0] - 2026-07-24

### Added
- Feature `mail`: RFC 8621 JMAP for Mail types (`Mailbox`, `Email`, `Identity`, `EmailSubmission`, `SearchSnippet`).
- Feature `contacts`: RFC 9610 JMAP for Contacts types (`AddressBook`, `ContactCard` with JSContact RFC 9553 representation).
- Feature `calendars`: draft-ietf-jmap-calendars types (`Calendar`, `CalendarEvent` with JSCalendar RFC 8984 representation, `ParticipantIdentity`).
- Sharing rights models on `Mailbox`, `AddressBook`, and `Calendar`.

## [0.1.0] - 2026-06-15

### Added
- Initial release of core JMAP wire types per RFC 8620: Session resource, Request and Response envelopes, Invocation arrays, ResultReference back-references, Id and State primitives, MethodError and SetError taxonomy.
