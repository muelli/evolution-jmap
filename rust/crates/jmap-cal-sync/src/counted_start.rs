// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The number of occurrences of a series whose start is not a time of its rule.
//!
//! The server counts the start, but EDS does not. For example, a series starts on a Monday, with
//! a rule for each Tuesday and a count of 4. The server has 3 Tuesdays, and EDS shows 4.
//!
//! EDS thus gets the date of the last occurrence, which has one meaning for each program. A
//! `COUNT` from EDS becomes the number of occurrences that EDS shows.

use std::borrow::Cow;

use jmap_ical::ICalError;
use jmap_ical::event::{last_start_off_rule, starts_off_rule};
use jmap_proto::calendars::CalendarEvent;

/// `event` with a rule that EDS reads as the server does.
pub(crate) fn for_eds(event: &CalendarEvent) -> Cow<'_, CalendarEvent> {
    let Some(last) = last_start_off_rule(event) else {
        return Cow::Borrowed(event);
    };
    // EDS shows such a zone as UTC, so an end in UTC is too early there.
    let zone = event.time_zone.as_deref();
    let is_shown_as_utc = zone.is_some_and(|zone| zone.starts_with("Etc/GMT-"));
    let mut event = event.clone();
    if let Some(rule) = &mut event.recurrence_rule {
        match rule.count {
            Some(count) if is_shown_as_utc && count > 1 => rule.count = Some(count - 1),
            _ => (rule.count, rule.until) = (None, Some(last)),
        }
    }
    Cow::Owned(event)
}

/// [`jmap_ical::event_to_ical`] for EDS.
pub fn event_to_ical(event: &CalendarEvent) -> String {
    jmap_ical::event_to_ical(&for_eds(event))
}

/// [`jmap_ical::ical_to_event_with_iana_zones`] for a text from EDS.
pub(crate) fn ical_to_event_with_iana_zones(text: &str) -> Result<CalendarEvent, ICalError> {
    ical_to_event_preferring_zones(text, None)
}

/// [`jmap_ical::ical_to_event_preferring_zones`] for a text from EDS.
pub(crate) fn ical_to_event_preferring_zones(
    text: &str,
    held: Option<&CalendarEvent>,
) -> Result<CalendarEvent, ICalError> {
    let mut event = jmap_ical::ical_to_event_preferring_zones(text, held)?;
    // A count of 0 is an error in the text.
    let count = event.recurrence_rule.as_ref().and_then(|rule| rule.count);
    let count = count.filter(|count| *count > 0 && starts_off_rule(&event));
    if let (Some(count), Some(rule)) = (count, &mut event.recurrence_rule) {
        rule.count = Some(count.saturating_add(1));
    }
    Ok(event)
}
