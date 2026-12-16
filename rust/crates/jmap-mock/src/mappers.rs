// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! vCard, iCalendar and iTIP converters that a test gives to the mock.
//!
//! The mock does not map these formats itself. Without a converter,
//! `ContactCard/parse` and `CalendarEvent/parse` answer `unknownMethod`, and
//! `CalendarEvent/set` records no iTIP message.

use std::sync::Arc;

use jmap_proto::calendars::CalendarEvent;
use jmap_proto::contacts::ContactCard;

/// Converts vCard text to a card. `None` means that the text is not parsable.
pub type VcardParser = dyn Fn(&str) -> Option<ContactCard> + Send + Sync;

/// Converts iCalendar text to an event. `None` means that the text is not parsable.
pub type IcalParser = dyn Fn(&str) -> Option<CalendarEvent> + Send + Sync;

/// Writes the iTIP `VCALENDAR` text of an event for a method and an optional
/// recurrence id.
pub type ItipWriter = dyn Fn(&CalendarEvent, &str, Option<&str>) -> String + Send + Sync;

/// The converters of one mock server.
#[derive(Clone, Default)]
pub(crate) struct Mappers {
    pub(crate) vcard: Option<Arc<VcardParser>>,
    pub(crate) ical: Option<Arc<IcalParser>>,
    pub(crate) itip: Option<Arc<ItipWriter>>,
}
