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
    Kind, RULE, START, at_time, last_day, later_days, new_id, one_time_of, rule_lines, time_of,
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
    let later = if has_same_rule {
        later_days(&was, start, &Kind::of(&now), &now)
    } else {
        0
    };
    let last = Some(new_id(&last_day(old, &was)?, start, later));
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

/// The series `joined` with the last day that the user selected in `edited`, at the time of its
/// start.
///
/// The start of `joined` can be from another client. `None` means "no change", for example if the
/// end is the one of `was`.
pub(crate) fn with_end_at_start(joined: &str, edited: &str, was: &str) -> Option<String> {
    let lines = own_lines(joined);
    let (user, mut event) = (event_of(&own_lines(edited))?, event_of(&lines)?);
    one_time_of(&user).and(one_time_of(&event))?;
    let is_from_user = rule_lines(edited) == rule_lines(joined)
        && user.recurrence_rule != event_of(&own_lines(was))?.recurrence_rule;
    let has_same_start = user.start == event.start && Kind::of(&user) == Kind::of(&event);
    if has_same_start || !is_from_user {
        return None;
    }
    let last = last_day(local_end(&user)?, &user)?;
    let start = event.start.as_deref()?;
    let later = later_days(&user, start, &Kind::of(&event), &event);
    let last = new_id(&last, start, later);
    event.recurrence_rule.as_mut()?.until = Some(last);
    Some(with_rules_of(lines, &event, true, false))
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
