// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The answer of the user to a series, and the days of the series that have changes of their own.
//!
//! Evolution writes an answer to a series only into the series. It gives the changed days with
//! the old status of the user, so the answer would not count for them.

use std::collections::BTreeMap;

use jmap_ical::event_to_ical;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, Value};

use crate::later_part::{event_of, is_line_of, own_lines};
use crate::moved_days::{as_event, series_lines};
use crate::moved_start::{in_zone, named_days, path_of};
use crate::{address_key, answers, method, own_participant, pin_status, pinned_status};

/// The status of a user who did not answer, as RFC 8984 section 4.4.6 names it.
const NO_ANSWER: &str = "needs-action";

const PARTICIPANTS: &str = "participants";

/// Whether `icalendar` is the user's own answer from the calendar.
pub fn is_reply(icalendar: &str) -> bool {
    method(icalendar).is_some_and(|method| method.eq_ignore_ascii_case("REPLY"))
}

/// Whether `message` has a series with changed days, and can have an answer to it.
pub fn has_changed_days(message: &str) -> bool {
    let is_answer = || {
        method(message).is_some_and(|method| {
            ["REPLY", "REQUEST"]
                .iter()
                .any(|name| method.eq_ignore_ascii_case(name))
        })
    };
    has_series_and_days(message) && is_answer()
}

/// Whether `text` has one series and at least one changed day.
pub(crate) fn has_series_and_days(text: &str) -> bool {
    let days = text.matches("\nRECURRENCE-ID").count();
    days > 0 && text.matches("\nBEGIN:VEVENT").count() == days + 1
}

/// [`on_changed_days`] for a save of the series in `text`, if its answer is not in `held`.
///
/// `held` is the event on the server, and `was` is the event that the calendar showed. If one of
/// them has the answer already, the user answered one day only, and each other day keeps its
/// status.
pub(crate) fn on_days_of_new_answer(
    text: &str,
    was: Option<&CalendarEvent>,
    held: &CalendarEvent,
    own: &[String],
) -> Option<String> {
    let series = event_of(&series_lines(text)?)?;
    let answer = status_of(&series, own);
    if answer == status_of(held, own) || was.is_some_and(|was| answer == status_of(was, own)) {
        return None;
    }
    on_changed_days(text, &texts_of(held), own)
}

/// The texts of `event` and its changed days, as the calendar shows them.
pub(crate) fn texts_of(event: &CalendarEvent) -> Vec<String> {
    let text = event_to_ical(event);
    let parts = text.match_indices("BEGIN:VEVENT");
    parts.map(|(at, _)| text[at..].to_owned()).collect()
}

/// The `UID` of the event in `text`.
pub(crate) fn uid_of(text: &str) -> Option<String> {
    let lines = own_lines(text);
    let uid = lines.iter().find_map(|line| line.strip_prefix("UID:"))?;
    Some(uid.trim_end().to_owned())
}

/// `message` with the answer to the series also on each changed day that has no other answer.
///
/// `shown` has the texts of the series and its changed days from before the answer. `own` has the
/// [`address_key`]s of the user. `None` means "no change".
pub(crate) fn on_changed_days(message: &str, shown: &[String], own: &[String]) -> Option<String> {
    let series = event_of(&series_lines(message)?)?;
    let answer = status_of(&series, own).filter(|answer| *answer != NO_ANSWER)?;
    if !answers(&series, own) {
        return None;
    }
    let shown_series = shown.iter().find_map(|text| event_of(&series_lines(text)?));
    let before = shown_series
        .as_ref()
        .and_then(|series| status_of(series, own))
        .unwrap_or(NO_ANSWER);
    // The user gave this day no answer of its own.
    let is_open = |status: &str| status == NO_ANSWER || status == before;
    let shown_days: Vec<_> = shown.iter().filter_map(|text| day_of(text)).collect();
    let answer_of_day = |text: &str| {
        let (id, day) = day_of(text)?;
        let status = status_of(&day, own)?;
        let was = shown_days.iter().find(|(shown, _)| is_same_day(shown, &id));
        let was = was.and_then(|(_, day)| status_of(day, own));
        let is_own = |status: &&str| !is_open(status);
        // The mail can have an older answer than the calendar shows.
        let kept = was.map_or(Some(status), Some).filter(is_own);
        let new = kept.unwrap_or(answer);
        (new != status).then(|| new.to_owned())
    };

    let unfolded = message.replace("\r\n", "\n");
    let unfolded = unfolded.replace("\n ", "").replace("\n\t", "");
    let mut parts = unfolded.split("\nBEGIN:VEVENT\n");
    let mut text = parts.next()?.to_owned();
    let mut is_changed = false;
    for part in parts {
        let event = format!("BEGIN:VEVENT\n{part}");
        text.push('\n');
        if let Some(answer) = answer_of_day(&event) {
            is_changed = true;
            text.push_str(&with_answer(&event, &answer, own));
        } else {
            text.push_str(&event);
        }
    }
    is_changed.then(|| text.replace('\n', "\r\n"))
}

/// Whether a day of `event` has guests or an answer of its own.
pub(crate) fn has_days_with_guests(event: &CalendarEvent) -> bool {
    let days = event.recurrence_overrides.iter().flat_map(BTreeMap::values);
    let mut names = days.filter_map(Value::as_object).flat_map(Map::keys);
    names.any(|name| name.starts_with(PARTICIPANTS))
}

/// Writes the user's new answer into the days of `current` that state a status of the user.
///
/// A received message does not change such a day, because the organizer can have an older status.
/// `was` is the event before the user answered, and `now` has the answer.
pub(crate) fn pin_new_answers(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    [was, now]: [&CalendarEvent; 2],
    own: &[String],
) {
    for (id, held) in current.recurrence_overrides.iter().flatten() {
        let path = path_of(id);
        let entry = patch.get(&path).unwrap_or(held).as_object();
        let Some((entry, participant)) =
            entry.and_then(|entry| Some((entry, participant_in(entry, current, own)?)))
        else {
            continue;
        };
        let Some(status) = own_status(entry, participant) else {
            continue;
        };
        let answer = status_of_day(now, id, own)
            .filter(|answer| *answer != NO_ANSWER && status_of_day(was, id, own) != Some(*answer));
        let Some(answer) = answer else {
            continue;
        };
        if answer != status {
            let mut new = entry.clone();
            pin_status(&mut new, participant, answer.into());
            patch.insert(path, Value::Object(new));
        }
    }
}

/// Writes the user's answer to the series into each day of `current` that the user left open.
///
/// A message with a declined series does not have its changed days. `now` has the answer. The
/// series can have it already, if the organizer asked again for one day.
pub(crate) fn pin_on_open_days(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    now: &CalendarEvent,
    own: &[String],
) {
    let before = status_of(current, own);
    let Some(answer) = status_of(now, own).filter(|answer| *answer != NO_ANSWER) else {
        return;
    };
    for (id, held) in current.recurrence_overrides.iter().flatten() {
        let path = path_of(id);
        let entry = patch.get(&path).unwrap_or(held).as_object();
        let Some((entry, participant)) =
            entry.and_then(|entry| Some((entry, participant_in(entry, current, own)?)))
        else {
            continue;
        };
        let is_open =
            |status: &str| status != answer && (status == NO_ANSWER || Some(status) == before);
        if own_status(entry, participant).is_some_and(is_open) {
            let mut new = entry.clone();
            pin_status(&mut new, participant, answer.into());
            patch.insert(path, Value::Object(new));
        }
    }
}

/// The id of the user among the guests of a day with the override `entry` in `series`.
///
/// A guest list of the day can have other ids than that of the series.
pub(crate) fn participant_in<'a>(
    entry: &'a Map<String, Value>,
    series: &'a CalendarEvent,
    own: &[String],
) -> Option<&'a str> {
    let Some(guests) = entry.get(PARTICIPANTS) else {
        return own_participant(series, own).map(|(id, _)| id);
    };
    let is_own = |guest: &Value| {
        let address = guest.get("calendarAddress").and_then(Value::as_str);
        address.is_some_and(|address| own.contains(&address_key(address)))
    };
    let mut guests = guests.as_object()?.iter();
    guests
        .find(|(_, guest)| is_own(guest))
        .map(|(id, _)| id.as_str())
}

/// The user's status on the day `id` that `event` states, or `None` if it does not state the day.
fn status_of_day<'a>(event: &'a CalendarEvent, id: &str, own: &[String]) -> Option<&'a str> {
    let entry = event.recurrence_overrides.as_ref()?.get(id)?.as_object()?;
    own_status(entry, participant_in(entry, event, own)?).or_else(|| status_of(event, own))
}

/// The status of `participant` that the override `entry` states, or `None` for that of the series.
fn own_status<'a>(entry: &'a Map<String, Value>, participant: &str) -> Option<&'a str> {
    let stated = pinned_status(entry, participant).and_then(Value::as_str);
    // In a guest list, the server can omit the default value.
    stated.or_else(|| entry.contains_key(PARTICIPANTS).then_some(NO_ANSWER))
}

/// The key that the override of a day has in `series`.
///
/// `key` is the `RECURRENCE-ID` as `icalendar` writes it. Evolution names an unchanged day in UTC.
pub(crate) fn key_in_series(key: &str, icalendar: &str, series: &CalendarEvent) -> String {
    let days = named_days(icalendar);
    let day = days.iter().find(|day| day.start.as_deref() == Some(key));
    let zone = day.and_then(|day| day.time_zone.as_deref());
    let is_other = zone.is_some() && zone != series.time_zone.as_deref();
    is_other
        .then(|| in_zone(key, zone, series.time_zone.as_deref()))
        .flatten()
        .unwrap_or_else(|| key.to_owned())
}

/// The user's status in `event`, or `None` if the user is not one of its guests.
pub(crate) fn status_of<'a>(event: &'a CalendarEvent, own: &[String]) -> Option<&'a str> {
    let (_, participant) = own_participant(event, own)?;
    let status = participant.get("participationStatus");
    Some(status.and_then(Value::as_str).unwrap_or(NO_ANSWER))
}

/// The name of the changed day in `text`, and the day as an event.
pub(crate) fn day_of(text: &str) -> Option<(CalendarEvent, CalendarEvent)> {
    let mut lines = own_lines(text);
    let day = event_of(&lines)?;
    lines.retain(|line| is_line_of(line, "RECURRENCE-ID"));
    Some((named_days(&as_event(&lines)).pop()?, day))
}

/// Whether two names of a day, each in its own time zone, are the same day.
pub(crate) fn is_same_day(one: &CalendarEvent, other: &CalendarEvent) -> bool {
    let utc = |day: &CalendarEvent| in_zone(day.start.as_deref()?, day.time_zone.as_deref(), None);
    (one.start == other.start && one.time_zone == other.time_zone)
        || utc(one).is_some_and(|instant| Some(instant) == utc(other))
}

/// The unfolded `event` with `answer` as the status of the user.
fn with_answer(event: &str, answer: &str, own: &[String]) -> String {
    let mut open = 0;
    let lines = event.split('\n').map(|line| {
        if line.starts_with("END:") {
            open -= 1;
        } else if line.starts_with("BEGIN:") {
            open += 1;
        } else if open == 1 && is_line_of(line, "ATTENDEE") {
            // An alarm that sends a mail has attendees too, so only the event itself counts.
            let (parameters, address) = split_value(line);
            if own.contains(&address_key(address.trim())) {
                return with_partstat(&parameters, address, answer);
            }
        }
        line.to_owned()
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// The name and the parameters of a property `line`, and its value.
fn split_value(line: &str) -> (Vec<&str>, &str) {
    let mut is_quoted = false;
    let mut from = 0;
    let mut parameters = Vec::new();
    for (at, byte) in line.bytes().enumerate() {
        match byte {
            b'"' => is_quoted = !is_quoted,
            b';' if !is_quoted => {
                parameters.push(&line[from..at]);
                from = at + 1;
            }
            b':' if !is_quoted => {
                parameters.push(&line[from..at]);
                return (parameters, &line[at + 1..]);
            }
            _ => {}
        }
    }
    (vec![line], "")
}

fn with_partstat(parameters: &[&str], address: &str, answer: &str) -> String {
    let is_other = |parameter: &&&str| {
        let name = parameter.split('=').next();
        !name.is_some_and(|name| name.eq_ignore_ascii_case("PARTSTAT"))
    };
    let others: Vec<_> = parameters.iter().filter(is_other).copied().collect();
    let answer = answer.to_ascii_uppercase();
    format!("{};PARTSTAT={answer}:{address}", others.join(";"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "RECURRENCE-ID;TZID=Europe/Berlin:20261109T090000";

    fn event(id: &str, status: &str) -> String {
        let status = match status {
            "" => String::new(),
            status => format!(";PARTSTAT={status}"),
        };
        format!(
            "BEGIN:VEVENT\r\nUID:CE1\r\n{id}\r\nDTSTART;TZID=Europe/Berlin:20261109T090000\r\n\
             ORGANIZER:mailto:vera@example.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ida@example.com\r\n\
             ATTENDEE;CN=\"Doe; Olga: a\"{status};RSVP=TRUE:mailto:Olga@exa\r\n mple.com\r\n\
             BEGIN:VALARM\r\nACTION:EMAIL\r\nATTENDEE:mailto:olga@example.com\r\nEND:VALARM\r\n\
             END:VEVENT\r\n"
        )
    }

    fn message(events: &[String]) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nVERSION:2.0\r\n{}END:VCALENDAR\r\n",
            events.concat()
        )
    }

    fn own() -> Vec<String> {
        vec![address_key("mailto:olga@example.com")]
    }

    /// The status of the day after the answer `now` to a series that had `before`.
    fn day_after([before, now]: [&str; 2], [shown, given]: [&str; 2]) -> Option<String> {
        let rule = "RRULE:FREQ=WEEKLY";
        let shown = [event(rule, before), event(ID, shown)];
        let message = message(&[event(rule, now), event(ID, given)]);
        assert!(has_changed_days(&message));
        let text = on_changed_days(&message, &shown, &own())?;
        let (series, day) = text.split_once("RECURRENCE-ID").unwrap();
        assert!(series.contains(&format!("PARTSTAT={now};RSVP")), "{series}");
        assert!(day.contains("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ida@"));
        assert!(day.contains("ATTENDEE:mailto:olga@example.com\r\nEND:VALARM"));
        let (_, end) = day.split_once("ATTENDEE;CN=\"Doe; Olga: a\"").unwrap();
        let end = end.split_once(":mailto:Olga@example.com\r\n").unwrap().0;
        Some(end.to_owned())
    }

    #[test]
    fn a_day_with_no_answer_of_its_own_gets_the_answer_to_the_series() {
        let none = "NEEDS-ACTION";
        for (series, day, expected) in [
            ([none, "ACCEPTED"], [none, none], Some("ACCEPTED")),
            ([none, "ACCEPTED"], ["", ""], Some("ACCEPTED")),
            ([none, "DECLINED"], [none, none], Some("DECLINED")),
            (
                ["TENTATIVE", "ACCEPTED"],
                ["TENTATIVE", "TENTATIVE"],
                Some("ACCEPTED"),
            ),
            // The mail of the organizer does not know the status that the user has.
            (
                ["TENTATIVE", "ACCEPTED"],
                ["TENTATIVE", none],
                Some("ACCEPTED"),
            ),
            // The user has another answer for this day.
            ([none, "ACCEPTED"], ["DECLINED", "DECLINED"], None),
            ([none, "ACCEPTED"], ["DECLINED", none], Some("DECLINED")),
            (["ACCEPTED", "TENTATIVE"], ["DECLINED", "DECLINED"], None),
            // The mail has an older answer than the calendar.
            (
                [none, "ACCEPTED"],
                ["DECLINED", "TENTATIVE"],
                Some("DECLINED"),
            ),
            ([none, "ACCEPTED"], [none, "TENTATIVE"], Some("ACCEPTED")),
            // This is no answer, or the day has it already.
            (["ACCEPTED", none], ["ACCEPTED", "ACCEPTED"], None),
            ([none, "ACCEPTED"], ["ACCEPTED", "ACCEPTED"], None),
        ] {
            let expected = expected.map(|status| format!(";RSVP=TRUE;PARTSTAT={status}"));
            assert_eq!(day_after(series, day), expected, "{series:?} {day:?}");
        }
    }

    #[test]
    fn an_answer_to_an_unknown_series_counts_for_its_changed_days() {
        let message = message(&[event("X-A:1", "ACCEPTED"), event(ID, "NEEDS-ACTION")]);
        let text = on_changed_days(&message, &[], &own()).unwrap();
        assert_eq!(text.matches("PARTSTAT=ACCEPTED").count(), 2, "{text}");
        assert_eq!(text.matches("BEGIN:VEVENT").count(), 2);
        assert!(text.ends_with("END:VEVENT\r\nEND:VCALENDAR\r\n"));
    }

    #[test]
    fn a_save_with_no_new_answer_to_the_series_changes_no_day() {
        let text = message(&[event("X-A:1", "ACCEPTED"), event(ID, "NEEDS-ACTION")]);
        let held = |status| event_of(&own_lines(&event("X-A:1", status))).unwrap();
        assert_eq!(
            on_days_of_new_answer(&text, None, &held("ACCEPTED"), &own()),
            None
        );
        // The calendar showed this answer, and the server has another one.
        let was = Some(held("ACCEPTED"));
        assert_eq!(
            on_days_of_new_answer(&text, was.as_ref(), &held("TENTATIVE"), &own()),
            None
        );
        let changed = on_days_of_new_answer(&text, None, &held("NEEDS-ACTION"), &own());
        assert_eq!(changed, on_changed_days(&text, &[], &own()));
        assert!(changed.is_some());
    }

    #[test]
    fn the_days_of_another_person_and_of_an_own_meeting_stay() {
        let events = [event("X-A:1", "ACCEPTED"), event(ID, "NEEDS-ACTION")];
        let theirs = message(&events);
        assert_eq!(on_changed_days(&theirs, &[], &[]), None);
        let other = [address_key("mailto:bob@example.com")];
        assert_eq!(on_changed_days(&theirs, &[], &other), None);
        let mine = theirs.replace("ORGANIZER:mailto:vera@", "ORGANIZER:mailto:olga@");
        assert_eq!(on_changed_days(&mine, &[], &own()), None);
    }

    #[test]
    fn only_an_answer_to_a_series_with_changed_days_counts() {
        let events = [event("X-A:1", "ACCEPTED"), event(ID, "NEEDS-ACTION")];
        let text = message(&events);
        assert!(has_changed_days(&text));
        assert!(has_changed_days(&text.replace("REPLY", "REQUEST")));
        assert!(!has_changed_days(&text.replace("REPLY", "PUBLISH")));
        assert!(!has_changed_days(&text.replace("REPLY", "CANCEL")));
        assert!(!has_changed_days(&message(&events[..1])));
        assert!(!has_changed_days(&message(&events[1..])));
    }

    #[test]
    fn a_day_has_its_name_in_the_zone_of_the_series() {
        let series = |zone: Option<&str>| {
            let mut series = CalendarEvent::default();
            series.time_zone = zone.map(str::to_owned);
            series
        };
        for (id, zone, expected) in [
            (
                ":20261109T080000Z",
                Some("Europe/Berlin"),
                "2026-11-09T09:00:00",
            ),
            (
                ":20261109T230000Z",
                Some("Europe/Berlin"),
                "2026-11-10T00:00:00",
            ),
            (":20261109T080000Z", Some("Etc/UTC"), "2026-11-09T08:00:00"),
            (
                ":20261109T080000",
                Some("Europe/Berlin"),
                "2026-11-09T08:00:00",
            ),
            (
                ";TZID=Europe/Berlin:20261109T090000",
                Some("Europe/Berlin"),
                "2026-11-09T09:00:00",
            ),
            (
                ";TZID=Europe/Berlin:20261109T090000",
                Some("America/New_York"),
                "2026-11-09T03:00:00",
            ),
        ] {
            let text = format!("BEGIN:VEVENT\r\nRECURRENCE-ID{id}\r\nEND:VEVENT\r\n");
            let key = named_days(&text).pop().unwrap().start.unwrap();
            assert_eq!(key_in_series(&key, &text, &series(zone)), expected, "{id}");
        }
    }
}
