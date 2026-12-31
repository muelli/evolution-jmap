// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The last day of a series after a save that does not change its end.
//!
//! The editor of Evolution shows only the day of an `UNTIL`, and writes this day at the time of
//! the start. An end earlier on that day thus moves after one more occurrence. EDS writes such an
//! end when it splits a series. A series of whole days that gets a time has the opposite fault.

use jiff::civil::DateTime;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, Value, json};

use crate::later_part::{event_of, own_lines};
use crate::moved_days::{series_lines, with_rules_of};
use crate::moved_start::{
    Kind, NO_SHIFT, RULE, START, at_time, last_day, new_id, one_time_of, rule_lines, shift_of_days,
    time_of,
};
use crate::patch::sorted_parts;

/// The text `edited` with the last day that the series has in `row`.
///
/// `row` has the text of the series in the calendar, and `base` its version on the server.
/// `None` means "no change", for example if the user selected a different end.
pub fn with_shown_end(edited: &str, row: &str, base: Option<&str>) -> Option<String> {
    let lines = own_lines(edited);
    let (was, mut now) = (event_of(&series_lines(row)?)?, event_of(&lines)?);
    // Other rules have more than one time in a day.
    one_time_of(&was).and(one_time_of(&now))?;
    let (old, new) = (local_end(&was)?, local_end(&now)?);
    let has_same_rule = rule_lines(edited) == rule_lines(row);
    // The upload then gives the end of the server its new time.
    if has_same_rule && base.is_some_and(|base| rule_lines(base) == rule_lines(row)) {
        return None;
    }
    if !has_same_rule && old.get(..10) != new.get(..10) {
        return None;
    }
    let start = now.start.as_deref()?;
    let shift = if has_same_rule {
        shift_of_days(&was, start, &Kind::of(&now), &now)
    } else {
        NO_SHIFT
    };
    let last = Some(new_id(&last_day(old, &was)?, start, shift));
    if last_day(new, &now) == last {
        return None;
    }
    let end = if last_day(old, &now) == last {
        Some(old.to_owned())
    } else {
        last
    };
    now.recurrence_rule.as_mut()?.until = end;
    Some(with_rules_of(lines, &now, true, false))
}

/// The `until` of `event`. `None` if it is not in local time, because the zone is not known.
fn local_end(event: &CalendarEvent) -> Option<&str> {
    let until = event.recurrence_rule.as_ref()?.until.as_deref()?;
    until.parse::<DateTime>().is_ok().then_some(until)
}

/// The series `joined` with the rule and the last day of `source`, at the time of its own start.
///
/// The start and the rule of `joined` can be from different texts. `None` means "no change".
pub(crate) fn with_rule_of(joined: &str, source: &str) -> Option<String> {
    let lines = own_lines(joined);
    let (source, event) = (event_of(&own_lines(source))?, event_of(&lines)?);
    one_time_of(&source).and(one_time_of(&event))?;
    let start = event.start.as_deref()?;
    let shift = shift_of_days(&source, start, &Kind::of(&event), &event);
    let last = new_id(&last_day(local_end(&source)?, &source)?, start, shift);
    let mut new = event.clone();
    new.recurrence_rule = source.recurrence_rule.clone();
    new.recurrence_rule.as_mut()?.until = Some(last);
    if has_same_rule_and_last_day(&event, &new) {
        return None;
    }
    Some(with_rules_of(lines, &new, true, false))
}

/// Whether the rules of the series `was` and `now` are equal, with the same last day.
///
/// The end can have another notation, and `now` can have another time of the day.
pub(crate) fn has_same_rule_and_last_day(was: &CalendarEvent, now: &CalendarEvent) -> bool {
    let day = |event: &CalendarEvent| {
        one_time_of(event)?;
        let last = last_day(local_end(event)?, event)?;
        Some(last.split_once('T')?.0.to_owned())
    };
    let endless = |event: &CalendarEvent| {
        let mut rule = event.recurrence_rule.as_ref().map(sorted_parts)?;
        rule.until = None;
        Some(rule)
    };
    day(was).is_some() && day(was) == day(now) && endless(was) == endless(now)
}

/// Whether the user did not change the rule of `was` in the editor, which wrote `edited`.
///
/// An editor writes the end again on the day that it shows. A different day is thus an end that the
/// user selected, also if the last day is the same. If the series also moves, only the last day
/// counts.
pub(crate) fn keeps_rule(was: &CalendarEvent, edited: &CalendarEvent) -> bool {
    let day = |event| local_end(event).and_then(|until| until.get(..10));
    let is_moved = was.start != edited.start || Kind::of(was) != Kind::of(edited);
    has_same_rule_and_last_day(was, edited) && (is_moved || day(was) == day(edited))
}

/// Gives the end in `patch` the time that the start has after it.
///
/// The user selected this end for `edited`. The start of `held` stays if another client also
/// moved the series.
pub(crate) fn move_end_with_start(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let start = patch.get(START).and_then(Value::as_str);
    let start = start.or(held.start.as_deref()).and_then(time_of);
    let last = |start: &str| {
        let is_moved = one_time_of(edited)? != start;
        let last = last_day(local_end(edited)?, edited).filter(|_| is_moved)?;
        Some(at_time(&last, start))
    };
    if let Some(last) = start.and_then(last)
        && let Some(rule) = patch.get_mut(RULE).and_then(Value::as_object_mut)
    {
        rule.insert("until".to_owned(), json!(last));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 02:00 in Berlin is 20:00 of the day before in New York.
    #[test]
    fn the_last_day_follows_a_start_on_the_day_before() {
        let event = |start: &str, until: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:1\r\nDTSTART;TZID={start}\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=DAILY;UNTIL={until}\r\nEND:VEVENT\r\n"
            )
        };
        let berlin = event("Europe/Berlin:20261228T020000", "20261230T010000Z");
        let new_york = |until| event("America/New_York:20261227T200000", until);
        let joined = with_rule_of(&new_york("20270106T010000Z"), &berlin);
        let joined = joined.unwrap();
        assert!(joined.contains("UNTIL=20261230T010000Z"), "{joined}");
        assert_eq!(with_rule_of(&new_york("20261230T010000Z"), &berlin), None);
    }

    #[test]
    fn only_another_day_as_the_end_is_a_change_of_the_rule() {
        let event = |start: &str, until: &str| {
            let lines = ["DTSTART;TZID=", start, "\r\nRRULE:FREQ=DAILY;UNTIL=", until];
            event_of(&[lines.concat() + "\r\n"]).unwrap()
        };
        let berlin = "Europe/Berlin:20261228T160000";
        let was = event(berlin, "20261231T145959Z");
        for (start, until, keeps) in [
            (berlin, "20261231T145959Z", true),
            (berlin, "20261230T150000Z", false),
            (berlin, "20261231T150000Z", false),
            ("Europe/Berlin:20261228T080000", "20261230T070000Z", true),
        ] {
            let edited = event(start, until);
            assert_eq!(keeps_rule(&was, &edited), keeps, "{start} {until}");
        }
        // In Tokyo, this end is on the next day.
        let was = event(berlin, "20261231T150000Z");
        let tokyo = event("Asia/Tokyo:20261228T160000", "20261231T150000Z");
        assert!(keeps_rule(&was, &tokyo));
    }
}
