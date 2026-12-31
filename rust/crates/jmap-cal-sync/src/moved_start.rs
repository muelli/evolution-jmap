// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A series that moves to another time of the day.
//!
//! If the user drags a whole series, Evolution changes only its start and its end. The deleted and
//! the changed days, and the end of the rule, still have the old time. A deleted day would then
//! return, a changed day would show two times, and the last day could get lost.

use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan;
use jiff::civil::DateTime;
use jmap_ical::event::rule_has_occurrence;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value, json};

use crate::counted_start::event_to_ical;
use crate::later_part::{RULES, event_of, is_line_of, own_lines};
use crate::patch::unescaped;

const OVERRIDES: &str = "recurrenceOverrides";
const RULE: &str = "recurrenceRule";
const START: &str = "start";

/// `current` with its days at the time that they have in `was`, the event that the user edited.
///
/// Another client, or an earlier save with no answer, can have moved the series since then. The
/// ids then name the same days on both sides. `None` means that the times are equal.
pub(crate) fn with_shown_days(
    current: &CalendarEvent,
    was: &CalendarEvent,
) -> Option<CalendarEvent> {
    let now = time_of_days(current)?;
    let held = |id: &str| current.recurrence_overrides.as_ref()?.get(id);
    // After a save with no answer, `was` has the new start and the days at the old time.
    let landed = || {
        let mut ids = was.recurrence_overrides.iter().flat_map(BTreeMap::keys);
        let id = ids.find(|id| held(id).is_none() && held(&at_time(id, now)).is_some());
        time_of(id?)
    };
    let shown = time_of_days(was).filter(|shown| *shown != now);
    with_days_at(current, was, shown.or_else(landed)?)
}

/// `current` with its days at `time`, or `None` if it has no such days.
fn with_days_at(current: &CalendarEvent, was: &CalendarEvent, time: &str) -> Option<CalendarEvent> {
    let now = time_of_days(current).filter(|now| *now != time)?;
    let held = current.recurrence_overrides.as_ref();
    let is_moved = |id: &str| time_of(id) == Some(now) && is_regular(current, id);
    let is_taken = |id: &String| held.is_some_and(|held| held.contains_key(&at_time(id, time)));
    let mut ids = held.into_iter().flat_map(BTreeMap::keys);
    if current.time_zone != was.time_zone || ids.any(|id| is_moved(id) && is_taken(id)) {
        return None;
    }
    let mut shown = current.clone();
    for days in shown.recurrence_overrides.iter_mut() {
        let moved = std::mem::take(days).into_iter().map(|(id, own)| {
            let id = if is_moved(&id) {
                at_time(&id, time)
            } else {
                id
            };
            (id, own)
        });
        *days = moved.collect();
    }
    Some(shown)
}

/// The event on the server for the search of an update with no answer.
///
/// `old` is the event before the update, and `sent` has the updates. The rows of the user still
/// name the days at the time in `old`.
pub(crate) fn with_days_before(
    current: CalendarEvent,
    old: &CalendarEvent,
    mut sent: impl Iterator<Item = CalendarEvent>,
) -> CalendarEvent {
    let now = time_of_days(&current);
    let has_landed = now.is_some() && sent.any(|sent| time_of_days(&sent) == now);
    let before = time_of_days(old).filter(|_| has_landed);
    let shown = before.and_then(|before| with_days_at(&current, old, before));
    shown.unwrap_or(current)
}

/// Gives the days of the series the time that the start has after `patch`.
///
/// `held` is the event on the server. `patch` is a change of `shown`, which is `held` or the
/// result of [`with_shown_days`]. The new `patch` is a change of `held`. `edited` is the text that
/// the user saved, or `None` for a text from another person.
pub(crate) fn move_days_with_start(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    shown: Option<&CalendarEvent>,
    was: &CalendarEvent,
    edited: Option<&str>,
) {
    let start = patch.get(START).and_then(Value::as_str);
    let start = start.or(held.start.as_deref()).and_then(time_of);
    let (Some(new), Some(old)) = (start.map(str::to_owned), time_of_days(held)) else {
        return;
    };
    let is_single = patch.get(RULE).is_some_and(Value::is_null);
    let is_other_kind = ["timeZone", "showWithoutTime"]
        .iter()
        .any(|property| patch.contains_key(*property));
    if shown.is_none() && (is_single || is_other_kind) {
        return;
    }
    let has_moved = old != new || shown.is_some();
    if has_moved
        && !patch.contains_key(RULE)
        && let Some(rule) = &held.recurrence_rule
        && let Some(until) = &rule.until
        && let Some(until) = moved_end(until, old, &new)
    {
        let mut rule = rule.clone();
        rule.until = Some(until);
        patch.insert(RULE.to_owned(), json!(rule));
    }
    let Some(mut days) = overrides_after(patch, shown.unwrap_or(held)) else {
        return;
    };
    let is_other = |id: &&String| time_of(id).is_some_and(|time| time != new);
    let is_new = |id: &String| {
        let mut events = [held, was]
            .into_iter()
            .flat_map(|event| &event.recurrence_overrides);
        !events.any(|days| days.contains_key(id))
    };
    let mut new_days = days.keys().filter(is_other).filter(|id| is_new(id));
    let can_be_between = held.time_zone == was.time_zone && new_days.next().is_some();
    let added = edited.filter(|_| can_be_between).map(added_days);
    // Offline, the user moved the series, changed this day and moved the series again. An
    // additional occurrence at another time has an RDATE.
    let is_between = |id: &String| {
        let is_added = added.as_ref().is_none_or(|added| added.contains(id));
        !is_added && is_new(id) && is_regular(held, &at_time(id, old))
    };
    let is_moved = |id: &String| {
        let is_shown = shown.is_some() && is_regular(held, &at_time(id, old));
        is_shown || has_moved && (is_regular(held, id) || is_regular(was, id))
    };
    // The change of a day between two moves is newer than one from before them.
    let (mut moved, before): (Vec<String>, Vec<String>) =
        days.keys().filter(is_other).cloned().partition(is_between);
    moved.extend(before.into_iter().filter(is_moved));
    if shown.is_none() && moved.is_empty() {
        return;
    }
    for id in moved {
        let Some(mut own) = days.remove(&id) else {
            continue;
        };
        // A start that only repeats the id would keep the day at the old time.
        if let Some(own) = own.as_object_mut()
            && own.get(START).and_then(Value::as_str) == Some(&id)
        {
            own.remove(START);
        }
        // The user can have changed the day also after the move, for example offline.
        days.entry(at_time(&id, &new)).or_insert(own);
    }
    set_overrides(patch, held, days);
}

/// Replaces the changes of single occurrences in `patch` with those from `held` to `days`.
fn set_overrides(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    days: BTreeMap<String, Value>,
) {
    patch.retain(|path, _| !path.starts_with(OVERRIDES));
    let none = BTreeMap::new();
    let held = held.recurrence_overrides.as_ref().unwrap_or(&none);
    if days == *held {
        return;
    }
    // RFC 8620 section 5.3: the parent of a patch path must exist.
    if held.is_empty() || days.is_empty() {
        let days = Some(days).filter(|days| !days.is_empty());
        patch.insert(OVERRIDES.to_owned(), json!(days));
        return;
    }
    let path = |id: &str| format!("{OVERRIDES}/{}", escape_pointer_segment(id));
    let gone = held.keys().filter(|id| !days.contains_key(*id));
    patch.extend(gone.map(|id| (path(id), Value::Null)));
    let new = days
        .into_iter()
        .filter(|(id, own)| held.get(id) != Some(own));
    patch.extend(new.map(|(id, own)| (path(&id), own)));
}

/// The text of the occurrence `edited` with the days of the new series at its new time.
///
/// For "this and future", EDS makes a new series of this text, and copies the deleted days and the
/// end of the rule. `None` means "no change".
pub fn part_at_new_time(edited: &str) -> Option<String> {
    let mut lines = own_lines(edited);
    let at = |name: &str| lines.iter().position(|line| is_line_of(line, name));
    let mut shown = lines.clone();
    shown[at("DTSTART")?] = lines[at("RECURRENCE-ID")?].replacen("RECURRENCE-ID", "DTSTART", 1);
    let (was, mut now) = (event_of(&shown)?, event_of(&lines)?);
    if was.time_zone != now.time_zone || was.show_without_time != now.show_without_time {
        return None;
    }
    let mut patch = Map::from_iter([(START.to_owned(), json!(now.start))]);
    move_days_with_start(&mut patch, &was, None, &was, None);
    let is_moved = |property: &str| patch.keys().any(|path| path.starts_with(property));
    let (has_new_end, has_new_days) = (is_moved(RULE), is_moved(OVERRIDES));
    if !has_new_end && !has_new_days {
        return None;
    }
    if has_new_end {
        now.recurrence_rule = serde_json::from_value(patch[RULE].clone()).ok()?;
    }
    if has_new_days {
        now.recurrence_overrides = overrides_after(&patch, &was);
    }
    // Each other line stays as EDS wrote it.
    let is_new = |line: &String| match RULES.iter().find(|name| is_line_of(line, name)) {
        Some(&"RRULE") => has_new_end,
        Some(_) => has_new_days,
        None => false,
    };
    lines.retain(|line| !is_new(line));
    let place = lines.len() - usize::from(lines.last()?.starts_with("BEGIN:"));
    let new = own_lines(&event_to_ical(&now));
    lines.splice(place..place, new.into_iter().filter(is_new));
    Some(format!("BEGIN:VEVENT\r\n{}END:VEVENT\r\n", lines.concat()))
}

/// The time of the day of each regular occurrence, or `None` if they have no common one.
fn time_of_days(event: &CalendarEvent) -> Option<&str> {
    let rule = event.recurrence_rule.as_ref()?;
    let is_daily = !["hourly", "minutely", "secondly"].contains(&rule.frequency.as_str());
    let parts = [&rule.by_hour, &rule.by_minute, &rule.by_second];
    let has_one_time = is_daily && parts.iter().all(|part| part.is_none());
    let is_timed = has_one_time && event.show_without_time != Some(true);
    time_of(event.start.as_deref()?).filter(|_| is_timed)
}

/// The time of a local date and time.
fn time_of(start: &str) -> Option<&str> {
    start.split_once('T').map(|(_, time)| time)
}

/// The day of `id` at `time`.
fn at_time(id: &str, time: &str) -> String {
    format!("{}T{time}", id.split('T').next().unwrap_or(id))
}

/// The ids of the additional occurrences that the series in `text` names.
fn added_days(text: &str) -> BTreeSet<String> {
    let parts = text.match_indices("BEGIN:VEVENT");
    let mut parts = parts.map(|(at, _)| own_lines(&text[at..]));
    let is_series = |lines: &Vec<String>| !lines.iter().any(|l| is_line_of(l, "RECURRENCE-ID"));
    let series = parts.find(is_series).and_then(|mut lines| {
        lines.retain(|line| !is_line_of(line, "EXDATE"));
        event_of(&lines)
    });
    let days = series.and_then(|series| series.recurrence_overrides);
    days.into_iter().flat_map(BTreeMap::into_keys).collect()
}

/// Whether `id` is the start of `event` or a time that its rule gives.
fn is_regular(event: &CalendarEvent, id: &str) -> bool {
    event.start.as_deref() == Some(id) || rule_has_occurrence(event, id)
}

/// The end of a series that has the same last day at the time `new` as it had at `old`.
///
/// `None` if `until` needs no change.
fn moved_end(until: &str, old: &str, new: &str) -> Option<String> {
    let time = time_of(until)?;
    let start = at_time(until, new);
    match (old <= time, new <= time) {
        (true, false) => Some(start),
        (false, true) => {
            let start: DateTime = start.parse().ok()?;
            Some(start.checked_sub(1.second()).ok()?.to_string())
        }
        _ => None,
    }
}

/// The overrides of `current` after `patch`. `None` if there are none, or if a path has no parent.
fn overrides_after(
    patch: &Map<String, Value>,
    current: &CalendarEvent,
) -> Option<BTreeMap<String, Value>> {
    if let Some(whole) = patch.get(OVERRIDES) {
        let whole = whole.as_object()?.clone().into_iter();
        return Some(whole.filter(|(_, own)| !own.is_null()).collect());
    }
    let mut left = current.recurrence_overrides.clone().unwrap_or_default();
    for (path, value) in patch {
        let path = path.strip_prefix(OVERRIDES);
        let Some(path) = path.and_then(|path| path.strip_prefix('/')) else {
            continue;
        };
        let mut names: Vec<String> = path.split('/').map(unescaped).collect();
        let last = names.pop()?;
        let mut names = names.iter();
        let Some(id) = names.next() else {
            match value {
                Value::Null => left.remove(&last),
                value => left.insert(last, value.clone()),
            };
            continue;
        };
        let mut parent = left.get_mut(id)?;
        for name in names {
            parent = parent.get_mut(name)?;
        }
        let parent = parent.as_object_mut()?;
        match value {
            Value::Null => parent.remove(&last),
            value => parent.insert(last, value.clone()),
        };
    }
    Some(left)
}
