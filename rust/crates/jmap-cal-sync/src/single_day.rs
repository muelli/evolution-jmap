// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A message about one day of a series, when the server holds only that day.
//!
//! The organizer can invite a guest to one day only. The server then holds an event with a
//! `recurrenceId` and no series (draft-ietf-jmap-calendars section 1.4.1). The calendar shows it
//! as an event of its own, so a message about that day is about the complete event.

use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::Value;

use crate::answer::{day_of, is_same_day, uid_of};
use crate::later_part::is_line_of;
use crate::moved_start::in_zone;
use crate::{CalSync, SyncError, method, read_occurrences};

const EVENT: &str = "BEGIN:VEVENT\n";
const RECURRENCE_ID: &str = "RECURRENCE-ID";

/// What a message about days of a series means for an event that is only one of these days.
#[derive(Debug, PartialEq)]
pub enum SingleDay {
    /// The message stays as it is.
    Unchanged,
    /// The message, which now names the complete event.
    Complete(String),
    /// The message cancels only days that the server does not hold. No change is necessary.
    NothingToCancel,
}

/// The uid of the event in `message`, if the message has only days of that one event.
pub fn uid_of_days(message: &str) -> Option<String> {
    let days = read_occurrences(message).ok()?;
    let mut uids = days.iter().map(|(_, day)| {
        day.uid
            .clone()
            .or_else(|| day.id.as_ref().map(Id::to_string))
    });
    let first = uids.next()??;
    uids.all(|uid| uid.as_ref() == Some(&first))
        .then_some(first)
}

/// Whether the calendar shows `rows` as one event that does not repeat.
fn is_one_event(rows: &[String]) -> bool {
    let has = |name| {
        let mut lines = rows.iter().flat_map(|row| row.lines());
        lines.any(|line| is_line_of(line, name))
    };
    !has("RRULE") && !has("RDATE")
}

impl CalSync {
    /// Makes `message` name the complete event, if the server holds only the day that it is about.
    ///
    /// `uid` is the answer of [`uid_of_days`], and `shown` has the rows of that event in the
    /// calendar. If the calendar shows a series, the message stays as it is, because EDS adds the
    /// shown days of that series to the save.
    pub fn as_complete_event(
        &self,
        message: &str,
        uid: &str,
        shown: &[String],
    ) -> Result<SingleDay, SyncError> {
        if !is_one_event(shown) {
            return Ok(SingleDay::Unchanged);
        }
        let id = match shown.first().and_then(|row| uid_of(row)) {
            Some(id) => Some(id),
            None => self.holding(uid)?,
        };
        let Some(id) = id else {
            return Ok(SingleDay::Unchanged);
        };
        match self.fetch(&id) {
            Ok(held) => {
                Ok(day_held(&held).map_or(SingleDay::Unchanged, |day| about(message, &day)))
            }
            // The save tells the user about it.
            Err(SyncError::NotFound(_)) => Ok(SingleDay::Unchanged),
            Err(failure) => Err(failure),
        }
    }
}

/// The name of the day that `held` is, if it is one day of a series.
fn day_held(held: &CalendarEvent) -> Option<CalendarEvent> {
    let text = |name| held.extra.get(name).and_then(Value::as_str);
    let zone = text("recurrenceIdTimeZone").or(held.time_zone.as_deref());
    let mut day = CalendarEvent::default();
    day.start = Some(text("recurrenceId")?.to_owned());
    day.time_zone = zone.map(str::to_owned);
    Some(day)
}

/// What `message` means for the event that is only the day `held`.
///
/// A server can refuse a changed day beside a `recurrenceId`, so a cancellation of another day
/// changes nothing.
fn about(message: &str, held: &CalendarEvent) -> SingleDay {
    let is_cancellation =
        || method(message).is_some_and(|method| method.eq_ignore_ascii_case("CANCEL"));
    match without_id(message, held) {
        Some(text) => SingleDay::Complete(text),
        None if is_cancellation() => SingleDay::NothingToCancel,
        None => SingleDay::Unchanged,
    }
}

/// `message` without the `RECURRENCE-ID` of the event that names `held`.
fn without_id(message: &str, held: &CalendarEvent) -> Option<String> {
    let message = unfolded(message);
    let is_held = |event: &&str| day_of(event).is_some_and(|(day, _)| is_named(held, &day));
    let event = events_in(&message).find(is_held)?;
    let end = event.find("\nEND:VEVENT").unwrap_or(event.len());
    let lines = event[..end].split_inclusive('\n');
    let kept: String = lines
        .filter(|line| !is_line_of(line, RECURRENCE_ID))
        .collect();
    let text = message.replacen(&event[..end], &kept, 1);
    Some(text.replace('\n', "\r\n"))
}

/// Whether `name` is the day `held`.
///
/// A name without a time zone, for example a date, is a local time of the series. So is a name
/// in a zone that only the message defines, for example a Windows zone from Exchange.
fn is_named(held: &CalendarEvent, name: &CalendarEvent) -> bool {
    let zone = name.time_zone.as_deref();
    let start = name.start.as_deref().unwrap_or_default();
    if zone.is_some() && in_zone(start, zone, None).is_some() {
        is_same_day(name, held)
    } else {
        name.start == held.start
    }
}

fn unfolded(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.replace("\n ", "").replace("\n\t", "")
}

/// The text from the start of each event in `message` to the end of the message.
fn events_in(message: &str) -> impl Iterator<Item = &str> {
    let starts = message.match_indices(EVENT);
    starts.map(|(at, _)| &message[at..])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn day(uid: &str, id: &str) -> String {
        format!("BEGIN:VEVENT\r\nUID:{uid}\r\n{id}DTSTART:20270210T100000Z\r\nEND:VEVENT\r\n")
    }

    fn held(id: &str, zone: Option<&str>) -> CalendarEvent {
        let event = json!({ "recurrenceId": id, "recurrenceIdTimeZone": zone });
        day_held(&serde_json::from_value(event).unwrap()).unwrap()
    }

    const IN_BERLIN: &str = "RECURRENCE-ID;TZID=Europe/Berlin:20270210T100000\r\n";

    #[test]
    fn only_a_message_with_days_of_one_event_counts() {
        let uid = |events: &str| {
            uid_of_days(&format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n"
            ))
        };
        let one = day("a", IN_BERLIN);
        assert_eq!(uid(&one).as_deref(), Some("a"));
        assert_eq!(uid(&one.repeat(2)).as_deref(), Some("a"));
        assert_eq!(uid(&(one.clone() + &day("b", IN_BERLIN))), None);
        assert_eq!(uid(&(one + &day("a", ""))), None);
        assert_eq!(uid(&day("a", "")), None);
        assert_eq!(uid(""), None);
    }

    #[test]
    fn a_day_has_the_same_name_in_each_time_zone() {
        let berlin = held("2027-02-10T10:00:00", Some("Europe/Berlin"));
        for id in [
            IN_BERLIN,
            "RECURRENCE-ID:20270210T090000Z\r\n",
            "RECURRENCE-ID;TZID=W. Europe Standard Time:20270210T100000\r\n",
            "RECURRENCE-ID;TZID=Asia/Tokyo:\r\n 20270210T180000\r\n",
        ] {
            let text = without_id(&day("a", id), &berlin);
            assert_eq!(text, Some(day("a", "")), "{id}");
        }
        let windows = "RECURRENCE-ID;TZID=W. Europe Standard Time:20270210T110000\r\n";
        assert_eq!(without_id(&day("a", windows), &berlin), None);
        let other = day("a", "RECURRENCE-ID:20270210T100000Z\r\n");
        assert_eq!(without_id(&other, &berlin), None);
        // A name without a time zone counts in that of the series, also if the digits are the
        // same instant in UTC.
        let digits = |time| day("a", &format!("RECURRENCE-ID:20270210T{time}\r\n"));
        assert_eq!(without_id(&digits("100000"), &berlin), Some(day("a", "")));
        assert_eq!(without_id(&digits("090000"), &berlin), None);
        let whole = day("a", "RECURRENCE-ID;VALUE=DATE:20270210\r\n");
        let name = held("2027-02-10T00:00:00", None);
        assert_eq!(without_id(&whole, &name), Some(day("a", "")));
    }

    /// The organizer gives one day of an all-day series a time.
    #[test]
    fn a_whole_day_that_got_a_time_keeps_its_name() {
        let event = json!({
            "recurrenceId": "2027-02-10T00:00:00",
            "start": "2027-02-10T14:00:00",
            "timeZone": "Europe/Berlin",
        });
        let held = day_held(&serde_json::from_value(event).unwrap()).unwrap();
        let named = |date| day("a", &format!("RECURRENCE-ID;VALUE=DATE:{date}\r\n"));
        assert_eq!(without_id(&named("20270210"), &held), Some(day("a", "")));
        assert_eq!(without_id(&named("20270211"), &held), None);
    }

    #[test]
    fn only_the_day_that_the_server_holds_loses_its_name() {
        let second = day("a", "RECURRENCE-ID:20270217T090000Z\r\n");
        let first = day("a", IN_BERLIN);
        let berlin = held("2027-02-10T10:00:00", Some("Europe/Berlin"));
        let both = without_id(&(second.clone() + &first), &berlin);
        assert_eq!(both, Some(second + &day("a", "")));
    }

    #[test]
    fn a_cancellation_of_another_day_cancels_nothing() {
        let berlin = held("2027-02-10T10:00:00", Some("Europe/Berlin"));
        let mail = |method: &str, events: &str| {
            format!("BEGIN:VCALENDAR\r\nMETHOD:{method}\r\n{events}END:VCALENDAR\r\n")
        };
        let other = day("a", "RECURRENCE-ID:20270217T090000Z\r\n");
        let nothing = about(&mail("cancel", &other), &berlin);
        assert_eq!(nothing, SingleDay::NothingToCancel);
        let request = about(&mail("REQUEST", &other), &berlin);
        assert_eq!(request, SingleDay::Unchanged);
        for method in ["CANCEL", "REQUEST"] {
            let both = about(&mail(method, &(day("a", IN_BERLIN) + &other)), &berlin);
            let expected = mail(method, &(day("a", "") + &other));
            assert_eq!(both, SingleDay::Complete(expected));
        }
    }
}
