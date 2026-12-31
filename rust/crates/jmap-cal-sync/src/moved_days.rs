// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The texts of the deleted and the changed days after a move of their series.
//!
//! The upload of a change gives these days their new time, because it knows the event on the
//! server. A series that no server has, and a split of a series that moved offline, have only
//! the texts of the calendar.

use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, json};

use crate::counted_start::event_to_ical;
use crate::later_part::{RULES, TIMES, event_of, is_line_of, own_lines};
use crate::moved_start::{
    ALL_DAY, Kind, OVERRIDES, RULE, RegularDays, START, TIME_ZONE, at_time, in_zone, later_days,
    move_days_with_start, named_days, new_id, one_time_of, overrides_after, rule_lines, time_of,
};

/// The series `edited` with its deleted days and its end at its new time.
///
/// `was` has the series before the user moved it. `edited` can have the id of the first
/// occurrence, from which on the user changes the series. `None` means "no change".
pub fn series_at_new_time(edited: &str, was: &str) -> Option<String> {
    let is_id = |line: &String| is_line_of(line, "RECURRENCE-ID");
    let (id, lines): (Vec<_>, Vec<_>) = own_lines(edited).into_iter().partition(is_id);
    let edited = &*as_event(&lines);
    let (before, mut now) = (event_of(&series_lines(was)?)?, event_of(&lines)?);
    name_days_in_zone(&mut now, edited);
    let is_other_kind = Kind::of(&before) != Kind::of(&now);
    let mut patch = Map::from_iter([
        (START.to_owned(), json!(now.start)),
        (
            OVERRIDES.to_owned(),
            json!(now.recurrence_overrides.clone().unwrap_or_default()),
        ),
    ]);
    if is_other_kind {
        patch.insert(TIME_ZONE.to_owned(), json!(now.time_zone));
        patch.insert(ALL_DAY.to_owned(), json!(now.show_without_time));
    }
    now.recurrence_rule.as_ref()?;
    let texts = Some([was, edited]);
    move_days_with_start(&mut patch, &before, None, [&before, &now], texts);
    let days = overrides_after(&patch, &before).unwrap_or_default();
    let shown = now.recurrence_overrides.clone().unwrap_or_default();
    // The lines of the days name the old kind, also if the ids stay equal.
    let has_new_days = days != shown || is_other_kind && !shown.is_empty();
    // An end that the user wrote stays.
    let has_same_rule = rule_lines(was) == rule_lines(edited);
    let rule = patch.remove(RULE).filter(|_| has_same_rule);
    if rule.is_none() && !has_new_days {
        return None;
    }
    let mut new = now;
    new.recurrence_overrides = Some(days);
    if let Some(rule) = &rule {
        new.recurrence_rule = serde_json::from_value(rule.clone()).ok()?;
    }
    let lines = id.into_iter().chain(lines).collect();
    Some(with_rules_of(lines, &new, rule.is_some(), has_new_days))
}

/// Gives the deleted days of `event` in a different time zone their id in its own one.
///
/// `text` is the text of `event`. It does not define its zones, so the mapping keeps the digits.
fn name_days_in_zone(event: &mut CalendarEvent, text: &str) {
    let zone = event.time_zone.clone();
    let Some(ids) = event
        .recurrence_overrides
        .as_mut()
        .filter(|_| zone.is_some())
    else {
        return;
    };
    let days = named_days(text).into_iter();
    let days = days.filter(|day| day.time_zone.is_some() && day.time_zone != zone);
    let moved: Vec<_> = days
        .filter_map(|day| {
            let id = day.start?;
            let new = in_zone(&id, day.time_zone.as_deref(), zone.as_deref())?;
            Some((new, ids.remove(&id)?))
        })
        .collect();
    ids.extend(moved);
}

/// The event `lines` with the rule and the days of `event`. Each other line stays.
pub(crate) fn with_rules_of(
    mut lines: Vec<String>,
    event: &CalendarEvent,
    has_new_rule: bool,
    has_new_days: bool,
) -> String {
    let is_new = |line: &String| match RULES.iter().find(|name| is_line_of(line, name)) {
        Some(&"RRULE") => has_new_rule,
        Some(_) => has_new_days,
        None => false,
    };
    lines.retain(|line| !is_new(line));
    let has_alarms = lines.last().is_some_and(|line| line.starts_with("BEGIN:"));
    let place = lines.len() - usize::from(has_alarms);
    let new = own_lines(&event_to_ical(event));
    lines.splice(place..place, new.into_iter().filter(is_new));
    as_event(&lines)
}

/// A series with its regular days.
type Series<'a> = (&'a CalendarEvent, RegularDays<'a>);

/// Each changed occurrence in `rows` at the time that its series `now` gives it.
///
/// `was` has the series before the user moved it. `None` means "no change", for example for an
/// additional occurrence, which has its own time.
pub fn occurrences_at_new_time(rows: &[String], now: &str, was: &str) -> Vec<Option<String>> {
    // The edit of the first occurrence and all later ones has the id of an occurrence.
    let now = event_of(&own_lines(now));
    let before = series_lines(was).and_then(|lines| event_of(&lines));
    let (Some(before), Some(now)) = (before, now) else {
        return vec![None; rows.len()];
    };
    let series = [&before, &now].map(|event| (event, RegularDays::of(event)));
    let rows = rows.iter();
    rows.map(|row| occurrence_at_new_time(row, was, &series))
        .collect()
}

fn occurrence_at_new_time(row: &str, was: &str, series: &[Series<'_>; 2]) -> Option<String> {
    let [(before, _), (now, _)] = *series;
    let mut lines = own_lines(row);
    let id_line = lines
        .iter()
        .find(|line| is_line_of(line, "RECURRENCE-ID"))?;
    let day = named_days(&as_event(std::slice::from_ref(id_line))).pop()?;
    let id = day_after_move(&day, was, series)?;
    let own = event_of(&lines)?;
    let day_of = |start: &Option<String>| start.as_deref()?.split('T').next().map(str::to_owned);
    let has_other_unit = Kind::of(&day).is_all_day != Kind::of(now).is_all_day;
    // The start only repeats the time of the series.
    let is_regular_start = Kind::of(&own) == Kind::of(&day) && own.start == day.start
        || has_other_unit && day_of(&own.start) == day_of(&day.start);
    let mut shown = now.clone();
    shown.recurrence_rule = None;
    shown.recurrence_overrides = None;
    shown.start = Some(id);
    let new_id_line = own_lines(&event_to_ical(&shown));
    let new_id_line = new_id_line
        .iter()
        .find(|line| is_line_of(line, "DTSTART"))?;
    let new_id_line = new_id_line.replacen("DTSTART", "RECURRENCE-ID", 1);
    let mut times = Vec::new();
    if is_regular_start || has_other_unit {
        if !is_regular_start {
            shown.start = Some(at_time(
                own.start.as_deref()?,
                time_of(now.start.as_deref()?)?,
            ));
        }
        let has_new_length = has_other_unit || own.duration == before.duration;
        if !has_new_length {
            shown.duration = own.duration;
        }
        times = own_lines(&event_to_ical(&shown));
        times.retain(|line| TIMES.iter().any(|name| is_line_of(line, name)));
    }
    let is_new = |line: &String| {
        is_line_of(line, "RECURRENCE-ID")
            || !times.is_empty() && TIMES.iter().any(|name| is_line_of(line, name))
    };
    lines.retain(|line| !is_new(line));
    times.push(new_id_line);
    lines.splice(0..0, times);
    Some(as_event(&lines))
}

/// The id that the occurrence `day` of the series in `was` has after the move to `now`.
fn day_after_move(day: &CalendarEvent, was: &str, series: &[Series<'_>; 2]) -> Option<String> {
    let [(before, regular_before), (now, regular_now)] = series;
    let start = now.start.as_deref()?;
    let id = day.start.as_deref()?;
    let (kind, old, new) = (Kind::of(day), Kind::of(before), Kind::of(now));
    if one_time_of(before).is_none() || one_time_of(now).is_none() {
        return None;
    }
    let id_in = |kind_of_series: &Kind| {
        let is_same = kind == *kind_of_series || kind.zone.is_none();
        let zones = [&kind.zone, &kind_of_series.zone].map(Option::as_deref);
        if is_same {
            Some(id.to_owned())
        } else {
            in_zone(id, zones[0], zones[1])
        }
    };
    let is_utc = kind.zone.as_deref() == Some("Etc/UTC");
    let is_day_of = |regular: &RegularDays<'_>, series_kind: &Kind| {
        let is_known_kind = kind == *series_kind || is_utc && !series_kind.is_all_day;
        is_known_kind
            .then(|| id_in(series_kind))?
            .filter(|id| regular.contains(id))
    };
    let after = if let Some(id) = is_day_of(regular_before, &old) {
        let later = if old == new {
            0
        } else {
            later_days(before, start, &new, now)
        };
        new_id(&id, start, later)
    } else if is_day_of(regular_now, &new).is_some() || has_day(was, id) {
        return None;
    } else {
        // The user changed this day between two moves.
        at_time(id, time_of(start)?)
    };
    let is_same = kind == new && after == id;
    (!is_same && regular_now.contains(&after)).then_some(after)
}

/// Whether `text` names the day `id`.
fn has_day(text: &str, id: &str) -> bool {
    let mut days = named_days(text).into_iter();
    days.any(|day| day.start.as_deref() == Some(id))
}

/// The lines of the event in `text` that is not a changed occurrence.
pub(crate) fn series_lines(text: &str) -> Option<Vec<String>> {
    let parts = text.match_indices("BEGIN:VEVENT");
    let mut parts = parts.map(|(at, _)| own_lines(&text[at..]));
    parts.find(|lines| !lines.iter().any(|line| is_line_of(line, "RECURRENCE-ID")))
}

/// The text of the event with the properties `lines`.
pub(crate) fn as_event(lines: &[String]) -> String {
    format!("BEGIN:VEVENT\r\n{}END:VEVENT\r\n", lines.concat())
}
