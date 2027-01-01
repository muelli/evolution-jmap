<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Changelog

All notable changes to the `jmap-ical` crate are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- `event::participant_roles` gives the roles of a participant from `roles`, or from the
  `isOwner` and `role` that replace it (jscalendarbis-25). `event_to_ical` and
  `event::holds_role` read both forms.
- `event::maps_recurrence` tells whether the rule of an event can go to iCalendar and
  back. It refuses what `maps_recurrence_rule` refuses, and a rule with so many
  occurrences that libical or evolution-data-server stops. `event_to_ical` leaves out
  such a rule, for example each rule by the second.
- `event::starts_off_rule` tells whether an event starts at a time that its rule does not
  give, and `event::last_start_off_rule` gives the last occurrence of such a series with
  a `count`. The `count` includes the start, but libical does not include it.
- `read_detached_inline_attachments` reads the files of each occurrence with its own
  `VEVENT`, also of an occurrence with no file.
- `InlineAttachment` and `ResolvedAttachment` have a `title` field for a file whose
  `FILENAME` differs from the `title` of its link. The `X-JMAP-TITLE` parameter of
  the `ATTACH` line carries it.
- `ends_after_on_the_wall_clock` tells whether the `DTEND` of a series is a given
  duration after its `DTSTART` on the wall clock. libical adds a duration this way
  when Evolution replaces `DURATION` with `DTEND`. Across a change of the clock,
  `ical_to_event` reads that end as a different, exact duration.
  `occurrence_ends_after_on_the_wall_clock` tells the same for one occurrence.
- `ical_to_event_with_iana_zones` reads an event as `ical_to_event` does, but gives
  an equal IANA time zone to a time zone that the file defines itself. JSCalendar 2.0
  permits only IANA names. `ical_to_event_preferring_zones` does the same, but takes
  the IANA time zones of a given event if they are equal.

### Fixed
- `ical_to_event` dropped leading `;` characters (or the whole value when it
  contained only semicolons) on unescaped `X-` lines such as `X-ALT-DESC` and
  `X-JMAP-UID`, because `calcard` discards leading empty semicolon-separated
  tokens on unknown properties. Leading semicolons are now preserved.
- `event_to_ical_with_all_attachments` did not write an occurrence with an empty list of
  files, so the occurrence showed the files of the series.
- `event_to_ical` left out the `ORGANIZER` of a meeting with guests when only
  `organizerCalendarAddress` named the organizer and no participant had the `owner`
  role. It now writes the line, also in each changed occurrence of a series, and
  aligns any matching non-owner guest's position, address casing, and `SENT-BY`
  with the synthesized `ORGANIZER` so round trips reach a fixed point.
- A reminder offset of `-PT0S` or `-P0D` is now read and written as `PT0S`, as
  libical does. Before, a save of a different change also sent the reminder.
- `ical_to_event` dropped an organizer or a guest whose address has a Unicode space
  at an edge, for example a no-break space. It now removes the space.
- `ical_to_event` read a `;` without an escape in `X-JMAP-UID` as a `,`, so the event
  got a different uid. libical writes this line without the escape.
- `ical_to_event` kept the time of day on a `DATE-TIME` `UNTIL` next to a `DATE`
  `DTSTART` (which Evolution's iTIP writer can emit), causing `event_to_ical` to
  re-export the all-day series as timed. It now keeps the date of `UNTIL` at midnight,
  matching libical's expansion and preserving `showWithoutTime`.
- `ical_to_event` read a `;` without an escape in `X-ALT-DESC` as a `,`, which
  damaged an HTML description. libical writes this line without the escape.
- `ical_to_event` read no feature from a `CONFERENCE` line with `FEATURE="AUDIO,VIDEO"`,
  which is how libical writes two features.
- `event_to_ical` and `scheduling_ical` emitted a `VTIMEZONE` whose `TZID` did not
  match its `DTSTART`, `EXDATE`, `RDATE`, or `RECURRENCE-ID` parameter when a custom
  time zone name contained control characters or trailing backslashes. Both now use
  the same cleaning, and `ical_to_event` applies the same control-character stripping
  when matching `VTIMEZONE` `TZID` properties against parameters.

## [0.9.1] - 2026-12-23

### Fixed
- `event_to_ical` left out the `RRULE` when the end of the rule was in UTC and the
  time zone of the event was unknown. It now writes the end in UTC.
- The documentation said to remove `id` before an import, which loses the `UID` of
  the file. It now says to move the value to `uid`, with an example.

## [0.9.0] - 2026-12-22

### Changed
- First release on crates.io. Up to 0.8.2-rc.3, the crate had the name
  `evolution-jmap-ical`. From this release on, the crate gets its version
  numbers independently of the evolution-jmap plugin.
- The API is the root of the crate. The modules are hidden from the documentation
  and can change in any release.
- `ICalError`, `InlineAttachment`, and `ResolvedAttachment` are non-exhaustive. Make
  attachments with `new`.
- `ResolvedAttachment` has no `size` field. The `SIZE` parameter is the length of
  the data.
- `MAPPED_PROPERTIES` and `OVERRIDE_PROPERTIES` are slices.
