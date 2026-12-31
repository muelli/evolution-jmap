// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The texts of the deleted and the changed days after a move of their series.
//!
//! The upload of a change gives these days their new time, because it knows the event on the
//! server. A series that no server has, and a split of a series that moved offline, have only
//! the texts of the calendar.

use std::cell::LazyCell;
use std::collections::BTreeSet;
use std::ops::Deref;

use jmap_object_sync::edit_base;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, json};

use crate::counted_start::event_to_ical;
use crate::later_part::{RULES, TIMES, event_of, is_line_of, own_lines};
use crate::moved_start::{
    ALL_DAY, Kind, NO_SHIFT, OVERRIDES, RULE, RegularDays, START, TIME_ZONE, added_days, at_time,
    in_zone, is_on_other_days, move_days_with_start, named_days, new_id, one_time_of,
    overrides_after, rule_lines, shift_of_days, shift_of_rule, time_of,
};
use crate::open_editor::with_later_changes;
use crate::shown_end::{keeps_rule, with_rule_of, with_shown_end};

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
    let known = LazyCell::new(|| ids_in(was));
    let rows = rows.iter();
    rows.map(|row| occurrence_at_new_time(row, &known, &series))
        .collect()
}

fn occurrence_at_new_time(
    row: &str,
    known: &impl Deref<Target = BTreeSet<String>>,
    series: &[Series<'_>; 2],
) -> Option<String> {
    let [(before, _), (now, _)] = *series;
    let mut lines = own_lines(row);
    let id_line = lines
        .iter()
        .find(|line| is_line_of(line, "RECURRENCE-ID"))?;
    let day = named_days(&as_event(std::slice::from_ref(id_line))).pop()?;
    let id = day_after_move(&day, known, series)?;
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
    let new_id_line = id_line_of(&shown)?;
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

/// The edited occurrence `edited` at the time that its series gives it now.
///
/// The user can have moved the series since the editor opened. `rows` has the texts of the series
/// and its occurrences, and `earlier` their earlier texts, the newest first. `None` means "no
/// change".
pub fn occurrence_after_moves<'a>(
    edited: &str,
    rows: &[String],
    earlier: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let day = day_of(edited)?;
    let id_in = |event: &CalendarEvent| day_in(&day, &Kind::of(event), &RegularDays::of(event));
    let is_day = |now: CalendarEvent| now.start == day.start && Kind::of(&now) == Kind::of(&day);
    let now = rows.iter().find(|row| series_lines(row).is_some())?;
    if id_in(&event_of(&series_lines(now)?)?).is_some()
        || rows.iter().flat_map(|row| named_days(row)).any(is_day)
    {
        return None;
    }
    occurrence_from_one_of(edited, &day, now, earlier)
}

/// The edited occurrence `edited` at the time that its series has in the text `now`.
///
/// `earlier` has the texts that the editor can have shown, the most probable first. `None` means
/// "no change".
pub fn occurrence_at_time_of<'a>(
    edited: &str,
    now: &str,
    earlier: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let now = as_event(&series_lines(now)?);
    occurrence_from_one_of(edited, &day_of(edited)?, &now, earlier)
}

/// The occurrence `edited` of the first series in `earlier` that has `day`, at its time in `now`.
fn occurrence_from_one_of<'a>(
    edited: &str,
    day: &CalendarEvent,
    now: &str,
    earlier: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let mut lines = own_lines(edited);
    lines.retain(|line| !is_line_of(line, "RECURRENCE-ID"));
    let (was, series) = earlier.into_iter().find_map(|text| {
        let mut event = event_of(&series_lines(text)?)?;
        event.start = Some(day_in(day, &Kind::of(&event), &RegularDays::of(&event))?);
        Some((text, event))
    })?;
    // For a series with no time zone, the editor writes the same digits in UTC.
    if series.time_zone.is_none() && day.time_zone.is_some() {
        for line in lines.iter_mut().filter(|line| {
            ["DTSTART", "DTEND"]
                .iter()
                .any(|name| is_line_of(line, name))
        }) {
            *line = line.replace("Z\r\n", "\r\n");
        }
    }
    // The editor can write the id in UTC, but the start in the zone of the series.
    lines.insert(0, id_line_of(&series)?);
    occurrences_at_new_time(&[as_event(&lines)], now, was).pop()?
}

/// The edited occurrence `edited` at the time that its series has in the version `now`.
///
/// Another client can have moved the series since the editor opened. `was` is the version that
/// the editor showed, and `rows` has the texts in the calendar. `None` means "no change", also if
/// only the time zone is different and `has_zones` is not set.
pub fn occurrence_in_later_version(
    edited: &str,
    rows: &[String],
    [was, now]: [&str; 2],
    has_zones: bool,
) -> Option<String> {
    let now = as_event(&series_lines(now)?);
    if !has_zones && !has_other_time(was, &now) {
        return None;
    }
    let day = day_of(edited)?;
    // An earlier save gave its row the new time, but the row kept the stamp.
    let stamp = revision_of_stamp(edited);
    let is_saved = |row: &&String| {
        let is_day = |own: CalendarEvent| {
            let id = id_in(&day, &Kind::of(&day), &Kind::of(&own));
            id.is_some() && id == own.start
        };
        revision_of_stamp(row) == stamp && day_of(row).is_some_and(is_day)
    };
    if let Some(row) = rows.iter().find(is_saved) {
        return with_id_of(edited, row);
    }
    occurrence_from_one_of(edited, &day, &now, [was])
}

/// The series `edited` as an edit of its version `now`, if the series has a different time there.
///
/// Another client or the user can have moved the series since the editor opened. `was` is the
/// version that the editor showed, and `stamp` is the stamp of `now`. The ids of the days then
/// name the same days on both sides. `None` means "no change".
pub fn series_in_later_version(edited: &str, [was, now]: [&str; 2], stamp: &str) -> Option<String> {
    let [was, now] = [as_event(&series_lines(was)?), as_event(&series_lines(now)?)];
    let kind = |text: &str| event_of(&own_lines(text)).map(|event| Kind::of(&event));
    if !has_other_time(&was, &now) && kind(&was) == kind(&now) {
        return None;
    }
    let joined = series_with_later_changes(edited, &was, &now);
    let joined = edit_base::unstamp(joined.as_deref().unwrap_or(edited)).0;
    Some(edit_base::stamp(&joined, "VEVENT", stamp))
}

/// The series `edited` with the changes from `was` to `now`, and with the correct last day.
///
/// This is [`with_later_changes`] for a series. The last day is the one that the user selected in
/// `edited`, or else the one of `now`. `None` means "no change".
pub fn series_with_later_changes(edited: &str, was: &str, now: &str) -> Option<String> {
    let with_rule = with_unchanged_rule(edited, was);
    let user = with_rule.as_deref().unwrap_or(edited);
    let joined = with_later_changes(user, was, now);
    // At another start, the end in `user` can name another day.
    let with_end = with_shown_end(edited, was, None);
    let shown = with_end.as_deref().unwrap_or(edited);
    let source = if has_same_rule(shown, was) {
        now
    } else {
        shown
    };
    let with_end = with_rule_of(joined.as_deref().unwrap_or(user), source);
    with_end.or(joined).or(with_rule)
}

/// Whether the user did not change the rule of `was` in `edited`.
///
/// The end of a series has another notation in another time zone, or if the series is "all day".
fn has_same_rule(edited: &str, was: &str) -> bool {
    let [edited, was] = [edited, was].map(|text| event_of(&own_lines(text)));
    let (Some(edited), Some(was)) = (edited, was) else {
        return false;
    };
    edited.recurrence_rule == was.recurrence_rule || keeps_rule(&was, &edited)
}

/// The series `edited` with the rule of `was`, if the user did not change it.
///
/// The editor writes the end of the series at the time of the start.
fn with_unchanged_rule(edited: &str, was: &str) -> Option<String> {
    let with_end = with_shown_end(edited, was, None);
    let lines = own_lines(with_end.as_deref().unwrap_or(edited));
    let (was, mut event) = (event_of(&own_lines(was))?, event_of(&lines)?);
    if !keeps_rule(&was, &event) {
        return with_end;
    }
    event.recurrence_rule = was.recurrence_rule;
    Some(with_rules_of(lines, &event, true, false))
}

/// The occurrence `edited` with the `RECURRENCE-ID` of `row`, or `None` for "no change".
pub fn with_id_of(edited: &str, row: &str) -> Option<String> {
    let is_id = |line: &String| is_line_of(line, "RECURRENCE-ID");
    let mut lines = own_lines(edited);
    let id = lines.iter_mut().find(|line| is_id(line))?;
    let of_row = own_lines(row).into_iter().find(is_id)?;
    if *id == of_row {
        return None;
    }
    *id = of_row;
    Some(as_event(&lines))
}

/// The day that the occurrence `text` names.
fn day_of(text: &str) -> Option<CalendarEvent> {
    let mut id = own_lines(text);
    id.retain(|line| is_line_of(line, "RECURRENCE-ID"));
    named_days(&as_event(&id)).pop()
}

/// The version that the stamp in `text` names.
fn revision_of_stamp(text: &str) -> Option<String> {
    let stamp = edit_base::unstamp(text).1?;
    stamp.split('.').next().map(str::to_owned)
}

/// Whether the series in the two texts start at a different time of the day, or are on
/// other days.
pub(crate) fn has_other_time(was: &str, now: &str) -> bool {
    let series = |text| event_of(&series_lines(text)?);
    let (was, now) = match (series(was), series(now)) {
        (Some(was), Some(now)) => (was, now),
        (was, now) => return was.is_some() || now.is_some(),
    };
    let time = |event: &CalendarEvent| event.start.as_deref().and_then(time_of).map(str::to_owned);
    time(&was) != time(&now) || is_on_other_days(&was, &now)
}

/// The `RECURRENCE-ID` line with the start of `event`.
fn id_line_of(event: &CalendarEvent) -> Option<String> {
    let lines = own_lines(&event_to_ical(event));
    let start = lines.iter().find(|line| is_line_of(line, "DTSTART"))?;
    Some(start.replacen("DTSTART", "RECURRENCE-ID", 1))
}

/// The id of `day` in a series of the kind `series` with the days `regular`, if it has this day.
fn day_in(day: &CalendarEvent, series: &Kind, regular: &RegularDays<'_>) -> Option<String> {
    let kind = Kind::of(day);
    let is_known_kind = kind == *series || is_in_utc(&kind) && !series.is_all_day;
    is_known_kind
        .then(|| id_in(day, &kind, series))?
        .filter(|id| regular.contains(id))
}

fn is_in_utc(kind: &Kind) -> bool {
    kind.zone.as_deref() == Some("Etc/UTC")
}

/// The id of `day`, which has the kind `kind`, in a series of the kind `series`.
fn id_in(day: &CalendarEvent, kind: &Kind, series: &Kind) -> Option<String> {
    let id = day.start.as_deref()?;
    if kind == series || kind.zone.is_none() {
        return Some(id.to_owned());
    }
    in_zone(id, kind.zone.as_deref(), series.zone.as_deref())
}

/// The id that the occurrence `day` has after the move of its `series`.
///
/// `known` has the ids that the text from before the move names.
fn day_after_move(
    day: &CalendarEvent,
    known: &impl Deref<Target = BTreeSet<String>>,
    series: &[Series<'_>; 2],
) -> Option<String> {
    let [(before, regular_before), (now, regular_now)] = series;
    let start = now.start.as_deref()?;
    let id = day.start.as_deref()?;
    let (kind, old, new) = (Kind::of(day), Kind::of(before), Kind::of(now));
    if one_time_of(before).is_none() || one_time_of(now).is_none() {
        return None;
    }
    let after = if let Some(id) = day_in(day, &old, regular_before) {
        let shift = if old == new {
            shift_of_rule(before, start, now).unwrap_or(NO_SHIFT)
        } else {
            shift_of_days(before, start, &new, now)
        };
        new_id(&id, start, shift)
    } else if day_in(day, &new, regular_now).is_some() || known.contains(id) {
        return None;
    } else {
        // The user changed this day between two moves. A time in UTC can have another date.
        let local = id_in(day, &kind, &new).filter(|_| is_in_utc(&kind));
        at_time(local.as_deref().unwrap_or(id), time_of(start)?)
    };
    let is_same = kind == new && after == id;
    (!is_same && regular_now.contains(&after)).then_some(after)
}

/// The ids of the days that `text` names, with the additional occurrences.
fn ids_in(text: &str) -> BTreeSet<String> {
    let days = named_days(text).into_iter();
    let days = days.filter_map(|day| day.start);
    days.chain(added_days(text)).collect()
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use jiff::ToSpan;
    use jiff::civil::DateTime;

    use super::*;

    /// The changed days of a daily series at `hour`, and the time that their move takes.
    fn move_days(hour: u32) -> (usize, Duration) {
        let days = (0..100).map(|day| {
            let day = DateTime::constant(2026, 2, 1, 0, 0, 0, 0).checked_add((2 * day).days());
            format!(":{}T{hour}0000\r\n", day.unwrap().strftime("%Y%m%d"))
        });
        let days: Vec<String> = days.collect();
        let added: String = days.iter().map(|day| format!("RDATE{day}")).collect();
        let deleted = days.iter().map(|day| day.replace("T17", "T10"));
        let deleted: String = deleted.map(|day| format!("EXDATE{day}")).collect();
        let series = |hour: u32| {
            let start = format!("DTSTART:20260131T{hour}0000\r\n");
            format!("BEGIN:VEVENT\r\n{start}RRULE:FREQ=DAILY\r\n{added}{deleted}END:VEVENT\r\n")
        };
        let row = |day: &String| as_event(&[format!("RECURRENCE-ID{day}DTSTART{day}")]);
        let rows: Vec<String> = days.iter().map(row).collect();
        let now = Instant::now();
        let moved = occurrences_at_new_time(&rows, &series(14), &series(10));
        (moved.iter().flatten().count(), now.elapsed())
    }

    /// Neither series has the day. In UTC, its date is the one of the day before.
    #[test]
    fn a_day_in_utc_that_the_series_does_not_have_goes_to_no_other_day() {
        let row = as_event(&["RECURRENCE-ID:20261229T210000Z\r\n".to_owned()]);
        let series = |hour: u32| {
            let start = format!("DTSTART;TZID=Pacific/Auckland:20261228T{hour}0000\r\n");
            as_event(&[start, "RRULE:FREQ=DAILY;COUNT=2\r\n".to_owned()])
        };
        let moved = occurrences_at_new_time(&[row], &series(14), &series(10));
        assert_eq!(moved, [None]);
    }

    /// The series had this other time zone between the two moves.
    #[test]
    fn a_day_from_between_two_moves_keeps_its_date() {
        let row = as_event(&["RECURRENCE-ID;TZID=Pacific/Auckland:20261229T100000\r\n".to_owned()]);
        let series = |hour: u32| {
            let start = format!("DTSTART;TZID=Europe/Berlin:20261228T{hour}0000\r\n");
            as_event(&[start, "RRULE:FREQ=DAILY;COUNT=3\r\n".to_owned()])
        };
        let moved = occurrences_at_new_time(&[row], &series(14), &series(10));
        let id = "RECURRENCE-ID;TZID=Europe/Berlin:20261229T140000\r\n";
        assert_eq!(moved, [Some(as_event(&[id.to_owned()]))]);
    }

    #[test]
    fn additional_occurrences_do_not_make_a_move_slow() {
        let (_, of_rule) = move_days(10);
        let (moved, added) = move_days(17);
        assert_eq!(moved, 0);
        assert!(
            added < 5 * of_rule,
            "{added:?}, days of the rule: {of_rule:?}"
        );
    }
}
