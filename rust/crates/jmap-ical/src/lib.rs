// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Converts between JMAP calendar events and iCalendar.
//!
//! JMAP servers give events as JSCalendar ([RFC 8984]). Most calendar programs
//! use iCalendar ([RFC 5545]). [`event_to_ical`] and [`ical_to_event`] convert
//! between the two. The events are [`CalendarEvent`] values of `jmap-proto`.
//!
//! ```
//! use jmap_ical::{event_to_ical, ical_to_event};
//!
//! let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n\
//!     BEGIN:VEVENT\r\nUID:lunch-1\r\nSUMMARY:Lunch\r\n\
//!     DTSTART;TZID=Europe/Berlin:20260112T120000\r\nDURATION:PT1H\r\n\
//!     RRULE:FREQ=WEEKLY;COUNT=4\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
//!
//! let event = ical_to_event(text)?;
//! assert_eq!(event.title.as_deref(), Some("Lunch"));
//! assert_eq!(event.start.as_deref(), Some("2026-01-12T12:00:00"));
//! assert_eq!(event.time_zone.as_deref(), Some("Europe/Berlin"));
//!
//! assert!(event_to_ical(&event).contains("RRULE:FREQ=WEEKLY;COUNT=4\r\n"));
//! # Ok::<(), jmap_ical::ICalError>(())
//! ```
//!
//! # Save an edited event
//!
//! iCalendar cannot show all data of a JSCalendar event. Do not replace the
//! event on the server with the result of [`ical_to_event`]. Instead:
//!
//! 1. Read the text that you gave to the user with [`ical_to_event`]. This is
//!    the baseline.
//! 2. Read the edited text with [`ical_to_event`] and compare the two events.
//! 3. Send only the differences, and only in [`MAPPED_PROPERTIES`], as a patch.
//! 4. Ask the `maps_*` functions about the event of the server first. If one of
//!    them returns `false`, the text did not show the whole value: leave that
//!    property alone.
//!
//! # Other functions
//!
//! - [`scheduling_ical`] writes an invitation, a reply, or a cancellation.
//! - [`read_occurrences`] reads a message about single occurrences.
//! - [`busy_periods_to_vfreebusy`] writes the busy times of a person.
//! - [`event_to_ical_with_attachments`] and [`read_inline_attachments`] handle
//!   attached files.
//! - [`resolve_canonical_time_zone`] finds the IANA name of a time zone,
//!   also from a Windows name.
//!
//! [RFC 5545]: https://www.rfc-editor.org/rfc/rfc5545
//! [RFC 8984]: https://www.rfc-editor.org/rfc/rfc8984
//! [`CalendarEvent`]: jmap_proto::calendars::CalendarEvent

// The modules are public for the evolution-jmap workspace and its tests only.
// The root exports are the API.
#[doc(hidden)]
pub mod attachments;
#[doc(hidden)]
pub mod error;
#[doc(hidden)]
pub mod event;
#[doc(hidden)]
pub mod freebusy;
mod iana;
#[doc(hidden)]
pub mod rule_cost;
mod zone;

pub use attachments::{
    DEFAULT_FILENAME, InlineAttachment, ResolvedAttachment, read_detached_inline_attachments,
    read_inline_attachments, read_occurrence_inline_attachments, sanitize_filename,
    valid_media_type,
};
pub use error::ICalError;
pub use event::{
    MAPPED_PROPERTIES, MAX_DEPTH, OVERRIDE_PROPERTIES, WINDOWS_TIME_ZONES, creation_metadata,
    defines_time_zone, description_content_type, ends_after_on_the_wall_clock, event_to_ical,
    event_to_ical_with_all_attachments, event_to_ical_with_attachments, ical_to_event,
    ical_to_event_preferring_zones, ical_to_event_with_iana_zones, last_counted_start, maps_alerts,
    maps_keyword, maps_locations, maps_recurrence_override, maps_recurrence_rule, maps_time_zone,
    maps_virtual_locations, names_time_zone, occurrence_ends_after_on_the_wall_clock,
    prune_time_zones, read_occurrences, read_occurrences_in, resolve_canonical_time_zone,
    scheduling_ical, sends_recurrence_override, strip_unmapped_time_zones, time_zone_definition,
    unique_tzid_to_iana, unstateable_until, windows_time_zone_to_iana,
};
pub use freebusy::{busy_periods_to_vfreebusy, free_busy_type};
pub use iana::new_zone_name;

/// Compiles and runs the examples of the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
