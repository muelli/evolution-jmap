<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Changelog

All notable changes to the `jmap-vcard` crate are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- The field `uid` of an entry in `muelli.github.io:memberDetails` is the parameter
  `X-JMAP-UID` on the `EMAIL` line of that member, in both directions. A caller that
  sends a parsed card to a server removes this field first.

### Fixed
- `same_photo` takes two photos with equal bytes as the same photo when one of
  them has no media type, or when their image subtypes are known aliases (such
  as `jpg` and `jpeg`).
- A `PHOTO` line with no image type, or with `TYPE="X-EVOLUTION-UNKNOWN"`, gets
  the type of a PNG, JPEG, GIF or WebP image from its first bytes.

## [0.9.1] - 2026-12-23

### Changed
- The vendor properties and phone features start with `muelli.github.io:`, not
  `evolution-jmap.org:`. RFC 9553 needs a domain that the project controls.
  `card_to_vcard`, `maps_phone_feature`, and `states_phone_feature` still accept
  the old prefix.

## [0.9.0] - 2026-12-22

### Changed
- First release on crates.io. Up to 0.8.2-rc.3, the crate had the name
  `evolution-jmap-vcard`. From this release on, the crate gets its version
  numbers independently of the evolution-jmap plugin.
- The API is the root of the crate. The modules are hidden from the documentation
  and can change in any release.
- `VCardError` and `DataUri` are non-exhaustive.
