// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A series that moves to another time of the day.
//!
//! If the user drags a whole series, Evolution changes only its start and its end. The deleted and
//! the changed days, and the end of the rule, still have the old time. A deleted day would then
//! return, a changed day would show two times, and the last day could get lost.
//!
//! The same occurs if the user selects another time zone, or changes the series to or from
//! "all day".

use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan;
use jiff::civil::{Date, DateTime, Weekday};
use jiff::tz::TimeZone;
use jmap_ical::event::RuleOccurrences;
use jmap_ical::new_zone_name;
use jmap_proto::calendars::{CalendarEvent, NDay, RecurrenceRule};
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value, json};

use crate::later_part::{RULES, event_of, is_line_of, own_lines};
use crate::moved_days::{as_event, series_at_new_time, series_lines, with_rules_of};
use crate::patch::unescaped;
use crate::shown_end::{has_same_rule_and_last_day, move_end_with_start};

/// The days of the week as a rule names them.
const WEEKDAYS: [&str; 7] = ["mo", "tu", "we", "th", "fr", "sa", "su"];

pub(crate) const OVERRIDES: &str = "recurrenceOverrides";
pub(crate) const RULE: &str = "recurrenceRule";
pub(crate) const START: &str = "start";
pub(crate) const TIME_ZONE: &str = "timeZone";
pub(crate) const ALL_DAY: &str = "showWithoutTime";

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
    let is_other_day = is_on_other_days(was, current);
    let shown = time_of_days(was).filter(|shown| *shown != now || is_other_day);
    with_days_at(current, was, shown.or_else(landed)?)
}

/// `current` with its days at `time`, or `None` if it has no such days.
fn with_days_at(current: &CalendarEvent, was: &CalendarEvent, time: &str) -> Option<CalendarEvent> {
    let shift = shift_of_rule(was, current.start.as_deref()?, current).unwrap_or(NO_SHIFT);
    let now = time_of_days(current).filter(|now| *now != time || shift.is_some())?;
    let old_id = |id: &str| new_id(id, &at_time(id, time), shift.back());
    let held = current.recurrence_overrides.as_ref();
    let regular_current = RegularDays::of(current);
    let is_moved = |id: &str| time_of(id) == Some(now) && regular_current.contains(id);
    let is_taken = |id: &String| held.is_some_and(|held| held.contains_key(&old_id(id)));
    let mut ids = held.into_iter().flat_map(BTreeMap::keys);
    if current.time_zone != was.time_zone || ids.any(|id| is_moved(id) && is_taken(id)) {
        return None;
    }
    let mut shown = current.clone();
    for days in shown.recurrence_overrides.iter_mut() {
        let moved = std::mem::take(days).into_iter().map(|(id, own)| {
            let id = if is_moved(&id) { old_id(&id) } else { id };
            (id, own)
        });
        *days = moved.collect();
    }
    if has_same_rule_and_last_day(was, current) {
        shown.recurrence_rule = was.recurrence_rule.clone();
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
    sent: impl Iterator<Item = CalendarEvent>,
) -> CalendarEvent {
    let sent: Vec<CalendarEvent> = sent.collect();
    if let Some(shown) = with_old_kind(&current, old, &sent) {
        return shown;
    }
    let now = time_of_days(&current);
    let has_landed = now.is_some() && sent.iter().any(|sent| time_of_days(sent) == now);
    let before = time_of_days(old).filter(|_| has_landed);
    let shown = before.and_then(|before| with_days_at(&current, old, before));
    shown.unwrap_or(current)
}

/// Gives the days of the series the time that the start has after `patch`.
///
/// `held` is the event on the server. `patch` is a change of `shown`, which is `held` or the
/// result of [`with_shown_days`]. The new `patch` is a change of `held`. The user changed `was` to
/// `edited`. `texts` has the texts of these two, or `None` for a text from another person.
pub(crate) fn move_days_with_start(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    shown: Option<&CalendarEvent>,
    [was, edited]: [&CalendarEvent; 2],
    texts: Option<[&str; 2]>,
) {
    move_end_with_start(patch, held, edited);
    let days = DaysInNewZone::of(was, edited);
    keep_days_in_zone_of_server(patch, held, [was, edited], &days.regular);
    drop_old_ids(patch, held, edited, &days);
    move_unseen_added_days(patch, held, [was, edited], &days);
    let named = texts.map(|[_, text]| name_days_after_moves(patch, [was, edited], text));
    // If another client selected the new zone, the ids of the user stay as they are.
    let kind = Kind::after(patch, held);
    let start = patch.get(START).and_then(Value::as_str);
    let start = start.or(held.start.as_deref());
    let has_other_days = start == edited.start.as_deref() && is_on_other_days(was, edited);
    if let Some(texts) = texts
        && (kind != Kind::of(was) || has_other_days)
        && kind == Kind::of(edited)
    {
        let named = named.unwrap_or_default();
        move_days_to_other_kind(patch, held, shown, [was, edited], texts, &named);
        return;
    }
    // Another client can have moved the series to other days.
    let shift = start
        .filter(|start| shown.is_some() && held.start.as_deref() == Some(*start))
        .and_then(|start| shift_of_rule(was, start, held))
        .unwrap_or(NO_SHIFT);
    let start = start.and_then(time_of);
    let (Some(new), Some(old)) = (start.map(str::to_owned), time_of_days(held)) else {
        return;
    };
    let is_single = patch.get(RULE).is_some_and(Value::is_null);
    let is_other_kind = [TIME_ZONE, ALL_DAY]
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
    let is_other = |id: &&String| time_of(id).is_some_and(|time| time != new || shift.is_some());
    let [regular_held, regular_was] = [held, was].map(RegularDays::of);
    let is_moved = |id: &String| {
        let is_shown =
            shown.is_some() && regular_held.contains(&new_id(id, &at_time(id, old), shift));
        let is_of_held = !shift.is_some() && regular_held.contains(id);
        is_shown || has_moved && (is_of_held || regular_was.contains(id))
    };
    let moved = days.keys().filter(is_other).filter(|id| is_moved(id));
    let moved: Vec<String> = moved.cloned().collect();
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
        let id = new_id(&id, &at_time(&id, &new), shift);
        days.entry(id).or_insert(own);
    }
    set_overrides(patch, held, days);
}

/// Gives the days of `edited` their ids in the zone of `held`, if another client selected that
/// zone and the zone of the user does not go to the server.
fn keep_days_in_zone_of_server(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    [was, edited]: [&CalendarEvent; 2],
    new_ids: &BTreeMap<String, String>,
) {
    let kind = Kind::after(patch, held);
    let is_of_server = kind == Kind::of(held) && ![was, edited].map(Kind::of).contains(&kind);
    let Some(start) = held.start.as_deref().filter(|_| is_of_server) else {
        return;
    };
    let Some(mut days) = overrides_after(patch, held).filter(|_| !new_ids.is_empty()) else {
        return;
    };
    let shift = shift_of_days(was, start, &kind, held);
    let moved = new_ids.iter();
    let moved: Vec<_> = moved
        .filter_map(|(old_id, id)| Some((old_id, days.remove(id)?)))
        .collect();
    for (old_id, own) in moved {
        let id = new_id(old_id, start, shift);
        // A day that the user did not change stays as another client changed it.
        let is_unchanged = day_in(was, old_id) == Some(&own);
        let of_server = day_in(held, &id).filter(|_| is_unchanged).cloned();
        days.insert(id, of_server.unwrap_or(own));
    }
    set_overrides(patch, held, days);
}

/// Removes the old id of each additional occurrence, which has a new one after the change of the
/// zone. The old id of one day can be the new id of another day, which stays.
///
/// If another client changed the occurrence, the patch does not remove the old id.
fn drop_old_ids(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    edited: &CalendarEvent,
    in_new_zone: &DaysInNewZone,
) {
    let new_ids = &in_new_zone.added;
    if new_ids.is_empty() || Kind::after(patch, held) != Kind::of(edited) {
        return;
    }
    let Some(mut days) = overrides_after(patch, held) else {
        return;
    };
    for (old_id, id) in new_ids {
        if days.contains_key(id) && !in_new_zone.ids().any(|(_, id)| id == old_id) {
            days.remove(old_id);
        }
    }
    set_overrides(patch, held, days);
}

/// Gives each additional occurrence that only the server has its id in the zone of `edited`.
///
/// The user did not see it, so the edited event does not name it. It stays at the same instant.
fn move_unseen_added_days(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    [was, edited]: [&CalendarEvent; 2],
    in_new_zone: &DaysInNewZone,
) {
    // If another client changed the zone too, the ids are not in the old zone.
    let old_zone = in_new_zone.old_zone.as_deref();
    if old_zone.is_none() || old_zone != held.time_zone.as_deref() {
        return;
    }
    let of_rule = RegularDays::of(held);
    let unseen = held.recurrence_overrides.iter().flatten();
    let unseen = unseen.filter(|(id, _)| !of_rule.contains(id) && day_in(was, id).is_none());
    let unseen: Vec<_> = unseen
        .filter_map(|(id, own)| {
            Some((id, in_zone(id, old_zone, edited.time_zone.as_deref())?, own))
        })
        .collect();
    let Some(mut days) = overrides_after(patch, held).filter(|_| !unseen.is_empty()) else {
        return;
    };
    // The new id of a day can be the old id of another one, so all days leave their old ids first.
    for (id, _, _) in &unseen {
        if day_in(edited, id).is_none() {
            days.remove(*id);
        }
    }
    for (id, new_id, own) in unseen {
        let mut own = own.clone();
        in_new_zone.keep_instant(id, &mut own, true);
        days.entry(new_id).or_insert(own);
    }
    set_overrides(patch, held, days);
}

/// Gives a day that the user changed between two moves of the series its id in `edited`.
///
/// Offline, the user can move the series, change a day, and move the series again. The upload
/// sees only the last move. `text`, the text of `edited`, still names the day as the user saw it.
///
/// The result has the ids that stay: those of the days that the user changed after the first
/// move, and those of the additional occurrences, which have an `RDATE`.
fn name_days_after_moves(
    patch: &mut Map<String, Value>,
    [was, edited]: [&CalendarEvent; 2],
    text: &str,
) -> BTreeSet<String> {
    let mut named = BTreeSet::new();
    let (Some(time), Some(_)) = (
        edited.start.as_deref().and_then(time_of),
        one_time_of(edited),
    ) else {
        return named;
    };
    let [before, after] = [was, edited].map(Kind::of);
    let added = added_days(text, &after);
    named.extend(added.iter().cloned());
    let known = |id: &str| {
        was.recurrence_overrides
            .as_ref()
            .is_some_and(|days| days.contains_key(id))
    };
    let mut renamed = Vec::new();
    let [regular_was, regular_edited] = [was, edited].map(RegularDays::of);
    for day in named_days(text) {
        let Some(shown) = day.start else {
            continue;
        };
        let kind = Kind {
            zone: day.time_zone,
            is_all_day: day.show_without_time == Some(true),
        };
        // The patch has the same instant in the new zone, or the same digits if one has no zone.
        let id = match (&kind.zone, &after.zone) {
            (Some(from), Some(to)) => in_zone(&shown, Some(from), Some(to)),
            _ => None,
        };
        let id = id.unwrap_or_else(|| shown.clone());
        if kind == before && regular_was.contains(&shown) {
            continue;
        }
        // The rule does not give this time, so it does not move with the series.
        if kind == before && known(&shown) || added.contains(&id) {
            named.insert(id);
            continue;
        }
        // EDS writes a deleted day in UTC, and the next move gives it the zone of the series.
        let is_utc = kind.zone.as_deref().is_some_and(|zone| zone == "Etc/UTC");
        if (kind == after || is_utc) && regular_edited.contains(&id) {
            named.insert(id);
            continue;
        }
        let in_old_zone = || in_zone(&shown, kind.zone.as_deref(), before.zone.as_deref());
        // A time in UTC can have another date than the day.
        let new = at_time(if is_utc { &id } else { &shown }, time);
        if is_utc && in_old_zone().is_some_and(|id| regular_was.contains(&id))
            || !regular_edited.contains(&new)
        {
            continue;
        }
        let whole = patch.get_mut(OVERRIDES).and_then(Value::as_object_mut);
        let (days, [from, to]) = match whole {
            Some(days) => (days, [id.clone(), new.clone()]),
            None => (&mut *patch, [&id, &new].map(|id| path_of(id))),
        };
        if let Some(mut own) = days.remove(&from) {
            if let Some(own) = own.as_object_mut() {
                follow_series(own, [&id, &shown], &kind, &after, time);
                if !own.contains_key(START) {
                    own.remove(TIME_ZONE);
                }
                // The length of a whole day is no change of the user.
                if kind.is_all_day && !after.is_all_day {
                    own.remove("duration");
                }
            }
            renamed.push((to, own));
        }
        named.insert(new);
    }
    // The new id of a day can be the old id of another one, so all days leave their old ids first.
    let days = match patch.get_mut(OVERRIDES) {
        Some(Value::Object(days)) => days,
        _ => patch,
    };
    for (id, own) in renamed {
        // The user can have changed the day also after the last move.
        days.entry(id).or_insert(own);
    }
    named
}

/// The path of the changes of the occurrence `id` in a patch.
pub(crate) fn path_of(id: &str) -> String {
    format!("{OVERRIDES}/{}", escape_pointer_segment(id))
}

/// The deleted and the changed days that `text` names, each with its start and its time zone.
pub(crate) fn named_days(text: &str) -> Vec<CalendarEvent> {
    days_in_lines(text, &["RECURRENCE-ID", "EXDATE"])
}

/// The days in the lines `names` of `text`, each with its start and its time zone.
pub(crate) fn days_in_lines(text: &str, names: &[&str]) -> Vec<CalendarEvent> {
    let parts = text.match_indices("BEGIN:VEVENT");
    let lines = parts.flat_map(|(at, _)| own_lines(&text[at..]));
    let lines = lines.filter(|line| names.iter().any(|name| is_line_of(line, name)));
    let days = lines.filter_map(|line| {
        let (parameters, days) = line.trim_end().rsplit_once(':')?;
        let parameters = parameters.find(';').map_or("", |at| &parameters[at..]);
        let days = days.split(',');
        let days = days.filter_map(|day| event_of(&[format!("DTSTART{parameters}:{day}\r\n")]));
        Some(days.collect::<Vec<_>>())
    });
    days.flatten().collect()
}

/// The time zone of an event, and whether it takes whole days.
#[derive(PartialEq)]
pub(crate) struct Kind {
    pub(crate) zone: Option<String>,
    pub(crate) is_all_day: bool,
}

impl Kind {
    pub(crate) fn of(event: &CalendarEvent) -> Self {
        Self {
            zone: event.time_zone.clone(),
            is_all_day: event.show_without_time == Some(true),
        }
    }

    /// The kind of `held` after `patch`.
    fn after(patch: &Map<String, Value>, held: &CalendarEvent) -> Self {
        let Self { zone, is_all_day } = Self::of(held);
        Self {
            zone: patch
                .get(TIME_ZONE)
                .map_or(zone, |zone| zone.as_str().map(str::to_owned)),
            is_all_day: patch
                .get(ALL_DAY)
                .map_or(is_all_day, |flag| flag == &Value::Bool(true)),
        }
    }
}

/// [`move_days_with_start`] for a series with another time zone, to or from "all day", or on
/// other days.
///
/// Evolution writes the old days in the old time zone. In `patch`, they are thus at the same
/// instant as before, which is not a day of the series any more. The ids in `named` stay.
fn move_days_to_other_kind(
    patch: &mut Map<String, Value>,
    held: &CalendarEvent,
    shown: Option<&CalendarEvent>,
    [was, now]: [&CalendarEvent; 2],
    [before, edited]: [&str; 2],
    named: &BTreeSet<String>,
) {
    let (old, new) = (Kind::of(was), Kind::after(patch, held));
    let start = patch.get(START).and_then(Value::as_str);
    let Some(start) = start.or(held.start.as_deref()).map(str::to_owned) else {
        return;
    };
    let (Some(new_time), Some(_)) = (time_of(&start), one_time_of(was)) else {
        return;
    };
    if patch.get(RULE).is_some_and(Value::is_null) {
        return;
    }
    let shift = shift_of_days(was, &start, &new, now);
    let new_id = |id: &str| new_id(id, &start, shift);
    if rule_lines(before) == rule_lines(edited) || !patch.contains_key(RULE) {
        patch.remove(RULE);
        let has_landed =
            Kind::of(held) == new && (old != new || held.start.as_deref() == Some(start.as_str()));
        if let Some(rule) = held.recurrence_rule.as_ref().filter(|_| !has_landed)
            && let Some(last) = rule
                .until
                .as_deref()
                .and_then(|until| last_day(until, held))
        {
            let mut rule = rule.clone();
            rule.until = Some(new_id(&last));
            patch.insert(RULE.to_owned(), json!(rule));
        }
    }
    let base = shown.unwrap_or(held);
    let Some(days) = overrides_after(patch, base) else {
        return;
    };
    // The patch has the days of the edited text at the
    // same instant in the new zone, and the days that the user did not see at the old time.
    let regular_was = RegularDays::of(was);
    let (mut edited_days, mut other_days, mut left) = (Vec::new(), Vec::new(), BTreeMap::new());
    for (id, own) in days {
        if named.contains(&id) {
            left.insert(id, own);
            continue;
        }
        let same_instant = in_zone(&id, new.zone.as_deref(), old.zone.as_deref());
        if let Some(old_id) = same_instant.filter(|id| regular_was.contains(id)) {
            edited_days.push((id, old_id, own));
        } else if regular_was.contains(&id) {
            other_days.push((id.clone(), id, own));
        } else {
            left.insert(id, own);
        }
    }
    if edited_days.is_empty() && other_days.is_empty() {
        return;
    }
    // The server can have a day at its new time already, after a save with no answer. A day that the
    // user changed is newer than that, and one that the user did not change is older. A day that the
    // user changed at its new time, after the move, is the newest.
    let shown_days = was.recurrence_overrides.as_ref();
    let mut unchanged = Vec::new();
    let server_days = base.recurrence_overrides.as_ref();
    let is_of_server =
        |id: &String, own: &Value| server_days.and_then(|days| days.get(id)) == Some(own);
    let follow = |id: &String, old_id: &String, own: &mut Value| {
        if let Some(own) = own.as_object_mut() {
            follow_series(own, [id, old_id], &old, &new, new_time);
        }
    };
    for (id, old_id, mut own) in edited_days {
        follow(&id, &old_id, &mut own);
        if shown_days.and_then(|days| days.get(&old_id)) == Some(&own) {
            unchanged.push((new_id(&old_id), own));
        } else {
            let id = new_id(&old_id);
            if left.get(&id).is_none_or(|left| is_of_server(&id, left)) {
                left.insert(id, own);
            }
        }
    }
    for (id, old_id, mut own) in other_days {
        follow(&id, &old_id, &mut own);
        left.entry(new_id(&old_id)).or_insert(own);
    }
    for (id, own) in unchanged {
        left.entry(id).or_insert(own);
    }
    set_overrides(patch, held, left);
}

/// How the days of a series follow its start.
///
/// If a month does not have the new day, for example the 31st, its last day takes the place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DayShift {
    /// Each day is this number of days later.
    Days(i32),
    /// Each day is this number of months later, and the first day of a month is now the second one.
    Months(i32, [MonthDay; 2]),
}

pub(crate) const NO_SHIFT: DayShift = DayShift::Days(0);

impl DayShift {
    fn is_some(self) -> bool {
        match self {
            Self::Days(days) => days != 0,
            Self::Months(months, [old, new]) => months != 0 || old != new,
        }
    }

    /// The shift from the new days to the old ones.
    fn back(self) -> Self {
        match self {
            Self::Days(days) => Self::Days(-days),
            Self::Months(months, [old, new]) => Self::Months(-months, [new, old]),
        }
    }

    /// The new date of the day `date`, or of the last day before it if the series is not on `date`.
    fn new_date(self, date: Date) -> Option<Date> {
        let (months, [old, new]) = match self {
            Self::Days(days) => return date.checked_add(days.days()).ok(),
            Self::Months(months, days) => (months, days),
        };
        let is_before = old.in_month(date)? > date;
        let month = date.first_of_month();
        let month = month.checked_add((months - i32::from(is_before)).months());
        new.in_month(month.ok()?)
    }
}

/// The one day in a month on which a series is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MonthDay {
    /// A day of the month. A negative number counts from the end of the month.
    Day(i8),
    /// For example the third Tuesday.
    Nth(i8, Weekday),
}

impl MonthDay {
    /// This day in the month of `date`, or the last one if the month does not have this day.
    fn in_month(self, date: Date) -> Option<Date> {
        let last = date.last_of_month();
        match self {
            Self::Day(day) if day > 0 => {
                let first = date.first_of_month();
                Some(first.checked_add((day - 1).days()).ok()?.min(last))
            }
            Self::Day(day) => {
                let day = last.checked_add((day + 1).days()).ok()?;
                Some(day.max(date.first_of_month()))
            }
            Self::Nth(nth, day) => Some(date.nth_weekday_of_month(nth, day).unwrap_or(last)),
        }
    }

    /// The day of a series with `rule` and `start`. `None` if it has other days in a month too.
    fn of(rule: &RecurrenceRule, start: Date) -> Option<Self> {
        let is_yearly = rule.frequency == "yearly";
        let has_month = match &rule.by_month {
            None => false,
            Some(months) if is_yearly && *months == [start.month().to_string()] => true,
            Some(_) => return None,
        };
        let is_named = rule.by_day.is_some() || rule.by_month_day.is_some();
        if rule.by_year_day.is_some()
            || rule.by_week_no.is_some()
            || is_yearly && is_named && !has_month
        {
            return None;
        }
        let day = match (rule.by_month_day.as_deref(), rule.by_day.as_deref()) {
            (None, None) => Self::Day(start.day()),
            (Some([day]), None) => Self::Day(i8::try_from(*day).ok()?),
            (None, Some([day])) => {
                let nth = match (day.nth_of_period, rule.by_set_position.as_deref()) {
                    (Some(nth), None) => nth,
                    (None, Some([nth])) => *nth,
                    _ => return None,
                };
                Self::Nth(i8::try_from(nth).ok()?, weekday(&day.day)?)
            }
            _ => return None,
        };
        (day.in_month(start)? == start).then_some(day)
    }
}

/// The day of the week that a rule names `name`.
fn weekday(name: &str) -> Option<Weekday> {
    let day = WEEKDAYS.iter().position(|day| *day == name)?;
    Weekday::from_monday_zero_offset(i8::try_from(day).ok()?).ok()
}

/// The id of the old day `id` in a series with the start `start`, if its days follow `shift`.
pub(crate) fn new_id(id: &str, start: &str, shift: DayShift) -> String {
    let id = at_time(id, time_of(start).unwrap_or_default());
    let new = |id: DateTime| {
        Some(
            shift
                .new_date(id.date())?
                .to_datetime(id.time())
                .to_string(),
        )
    };
    id.parse().ok().and_then(new).unwrap_or(id)
}

/// How the days of `was` move to a series with the start `start` in another zone.
///
/// The same instant can be the day before or the day after in the new zone. A start that is far
/// from its old instant is a new first day, and the other days keep their date. They also keep it
/// if the rule names them, for example "each Monday", and is equal in the new series `now`.
pub(crate) fn shift_of_days(
    was: &CalendarEvent,
    start: &str,
    new: &Kind,
    now: &CalendarEvent,
) -> DayShift {
    if let Some(shift) = shift_of_rule(was, start, now) {
        return shift;
    }
    let old = Kind::of(was);
    let days = was
        .start
        .as_deref()
        .and_then(|was| days_between(was, start));
    let Some(days) = days.filter(|days| days.abs() == 1) else {
        return NO_SHIFT;
    };
    let is_near = || {
        let old_start: DateTime = was.start.as_deref()?.parse().ok()?;
        let start = in_zone(start, new.zone.as_deref(), old.zone.as_deref())?;
        let start: DateTime = start.parse().ok()?;
        Some(start.duration_since(old_start).as_hours().abs() < 12)
    };
    let named_days = |event: &CalendarEvent| {
        let rule = event.recurrence_rule.clone()?;
        let days = (rule.by_day, rule.by_month_day, rule.by_year_day);
        Some(days).filter(|days| *days != (None, None, None))
    };
    let is_named = named_days(was).is_some() && named_days(was) == named_days(now);
    if old.is_all_day || new.is_all_day || is_named || is_near() == Some(false) {
        return NO_SHIFT;
    }
    DayShift::Days(days)
}

/// How many days later each day of the series `was` is, if `now` has the start `start`.
///
/// A weekly series is always on the day of the week of its start. A series with an interval, for
/// example each second week or day, is only in the weeks or on the days that its start selects.
/// `None` for each other rule, for example if it names more days than this one.
fn weekday_shift(was: &CalendarEvent, start: &str, now: &CalendarEvent) -> Option<i32> {
    let period = |event: &CalendarEvent, start: &str| {
        let rule = event.recurrence_rule.as_ref()?;
        one_time_of(event)?;
        let interval = interval_of(rule)?;
        if rule.frequency == "daily" {
            let is_regular = rule.by_day.is_none() && rule.by_month_day.is_none();
            return (interval > 1 && is_regular && rule.by_month.is_none()).then_some(interval);
        }
        let day = start.parse::<DateTime>().ok()?.weekday();
        let day = WEEKDAYS[usize::try_from(day.to_monday_zero_offset()).ok()?];
        let names_other = |days: &Vec<NDay>| !matches!(&days[..], [only] if only.day == day);
        let is_regular = !rule.by_day.as_ref().is_some_and(names_other);
        (rule.frequency == "weekly" && is_regular).then(|| interval.saturating_mul(7))
    };
    let old = was.start.as_deref()?;
    let (before, after) = (period(was, old)?, period(now, start)?);
    let is_weekly =
        |event: &CalendarEvent| Some(event.recurrence_rule.as_ref()?.frequency == "weekly");
    let period = match before == after {
        true => before,
        // The user also selected a different interval.
        false if is_weekly(was)? && is_weekly(now)? => 7,
        false => return None,
    };
    Some(days_between(old, start)? % period)
}

/// The interval of `rule`. `None` for 0, which a rule that is not valid can have.
fn interval_of(rule: &RecurrenceRule) -> Option<i32> {
    let interval = i32::try_from(rule.interval.unwrap_or(1)).ok()?;
    (interval > 0).then_some(interval)
}

/// How the days of `was` follow its start, if `now` has the start `start`.
///
/// `None` if the rule does not follow the start, for example if it names a day that is not the one
/// of the start. A series that repeats each day has a day on each date, so it is `None` too.
pub(crate) fn shift_of_rule(
    was: &CalendarEvent,
    start: &str,
    now: &CalendarEvent,
) -> Option<DayShift> {
    if let Some(days) = weekday_shift(was, start, now) {
        return Some(DayShift::Days(days));
    }
    one_time_of(was).and(one_time_of(now))?;
    let old = was.start.as_deref()?;
    let (old_rule, rule) = (was.recurrence_rule.as_ref()?, now.recurrence_rule.as_ref()?);
    let date = |start: &str| Some(start.parse::<DateTime>().ok()?.date());
    let (from, to) = (date(old)?, date(start)?);
    let interval = interval_of(rule)?;
    let is_same_interval = old_rule.interval.unwrap_or(1) == rule.interval.unwrap_or(1);
    if old_rule.frequency != rule.frequency {
        return None;
    }
    let unit = match rule.frequency.as_str() {
        // A day that both rules name can be the same day, or the one that was before it.
        "weekly" if is_same_interval => {
            let days = days_between(old, start)?;
            let [before, after] = [week_of(old_rule, from)?, week_of(rule, to)?];
            let new_days: BTreeSet<_> = before
                .iter()
                .map(|day| (day + days).rem_euclid(7))
                .collect();
            // With an interval, the days of one week must also be in one week after the move.
            let first = rule
                .first_day_of_week
                .as_deref()
                .map_or(Some(0), day_index)?;
            let week = |day: &i32| ((day - first).rem_euclid(7) + days).div_euclid(7);
            let weeks: BTreeSet<_> = before.iter().map(week).collect();
            let is_moved = before.is_disjoint(&after) || days % 7 == 0;
            return (new_days == after && is_moved && (interval == 1 || weeks.len() == 1))
                .then_some(DayShift::Days(days % interval.checked_mul(7)?));
        }
        "monthly" => 1,
        "yearly" => 12,
        _ => return None,
    };
    let days = [MonthDay::of(old_rule, from)?, MonthDay::of(rule, to)?];
    let month = |date: Date| i32::from(date.year()) * 12 + i32::from(date.month());
    // A start that is one or more whole intervals later moves no other day.
    let period = if is_same_interval {
        interval.checked_mul(unit)?
    } else {
        unit
    };
    let later = month(to) - month(from);
    let months = match later.checked_rem(period)? {
        0 if later > 0 && to.day() < from.day() => period,
        0 if later < 0 && to.day() > from.day() => -period,
        months => months,
    };
    Some(DayShift::Months(months, days))
}

/// The day of the week `name`, from 0 for Monday.
fn day_index(name: &str) -> Option<i32> {
    weekday(name).map(|day| i32::from(day.to_monday_zero_offset()))
}

/// The days of the week of a weekly series with `rule` and `start`, from 0 for Monday. `None` if
/// the day of the start is not one of them.
fn week_of(rule: &RecurrenceRule, start: Date) -> Option<BTreeSet<i32>> {
    let days = rule.by_day.as_ref()?.iter();
    let days: Option<BTreeSet<_>> = days.map(|day| day_index(&day.day)).collect();
    let start = i32::from(start.weekday().to_monday_zero_offset());
    days.filter(|days| days.contains(&start))
}

/// Whether the series `now` is on other days than `was`, because its days follow its start.
pub(crate) fn is_on_other_days(was: &CalendarEvent, now: &CalendarEvent) -> bool {
    let start = now.start.as_deref();
    let shift = start.and_then(|start| shift_of_rule(was, start, now));
    shift.is_some_and(DayShift::is_some)
}

/// `current` with the start, the kind and the ids of the days of `old`.
///
/// `None` if no update in `sent` gave the series the kind that it has now.
fn with_old_kind(
    current: &CalendarEvent,
    old: &CalendarEvent,
    sent: &[CalendarEvent],
) -> Option<CalendarEvent> {
    let (was, now) = (Kind::of(old), Kind::of(current));
    let has_landed = |sent: &&CalendarEvent| Kind::of(sent) == now && sent.start == current.start;
    let sent = sent.iter().find(has_landed).filter(|_| was != now)?;
    let start = current.start.as_deref()?;
    one_time_of(old)?;
    let shift = shift_of_days(old, start, &now, sent);
    let mut shown = current.clone();
    shown.start.clone_from(&old.start);
    shown.time_zone.clone_from(&old.time_zone);
    shown.show_without_time = old.show_without_time;
    if current.duration == sent.duration {
        shown.duration.clone_from(&old.duration);
    }
    if let (Some(rule), Some(before)) = (&mut shown.recurrence_rule, &old.recurrence_rule)
        && let Some(last) = before
            .until
            .as_deref()
            .and_then(|until| last_day(until, old))
        && rule.until == Some(new_id(&last, start, shift))
    {
        rule.until.clone_from(&before.until);
    }
    let days = old.recurrence_overrides.iter().flat_map(BTreeMap::keys);
    let sent_days = sent.recurrence_overrides.iter().flat_map(BTreeMap::keys);
    let sent_days =
        sent_days.filter_map(|id| in_zone(id, now.zone.as_deref(), was.zone.as_deref()));
    let days: BTreeSet<String> = days.cloned().chain(sent_days).collect();
    if let Some(held) = &mut shown.recurrence_overrides {
        let regular_old = RegularDays::of(old);
        let old_days = days.into_iter().filter(|id| regular_old.contains(id));
        let moved: Vec<_> = old_days
            .filter_map(|id| Some((held.remove(&new_id(&id, start, shift))?, id)))
            .collect();
        held.extend(moved.into_iter().map(|(own, id)| (id, own)));
    }
    Some(shown)
}

/// The days of a series that an edit names in another time zone.
///
/// Evolution writes the changed days in the old zone. In the edited event, their ids are thus the
/// same instants in the new zone.
#[derive(Default)]
pub(crate) struct DaysInNewZone {
    old_zone: Option<String>,
    /// The new ids of the days that the rule gives, by the old ids.
    regular: BTreeMap<String, String>,
    /// The same for the additional occurrences, which do not follow the series.
    added: BTreeMap<String, String>,
}

impl DaysInNewZone {
    /// The days of `edited`, which is `was` after the edit.
    pub(crate) fn of(was: &CalendarEvent, edited: &CalendarEvent) -> Self {
        let zones = [was, edited].map(|event| event.time_zone.as_deref());
        let [Some(old), Some(new)] = zones else {
            return Self::default();
        };
        if old == new {
            return Self::default();
        }
        let days = edited.recurrence_overrides.iter().flat_map(BTreeMap::keys);
        let days = days.filter_map(|id| Some((in_zone(id, Some(new), Some(old))?, id.clone())));
        let of_rule = RegularDays::of(was);
        let (regular, added) = days.partition(|(old_id, _)| of_rule.contains(old_id));
        Self {
            old_zone: was.time_zone.clone(),
            regular,
            added,
        }
    }

    /// The old and the new id of each day.
    fn ids(&self) -> impl Iterator<Item = (&String, &String)> {
        self.regular.iter().chain(&self.added)
    }

    /// `values` of days at their new ids.
    pub(crate) fn rename<T>(&self, mut values: BTreeMap<String, T>) -> BTreeMap<String, T> {
        let moved: Vec<_> = self
            .ids()
            .filter_map(|(old_id, id)| Some((id.clone(), values.remove(old_id)?)))
            .collect();
        values.extend(moved);
        values
    }

    /// `event` with each day at its new id and at the same instant, in the zone of `edited`.
    ///
    /// `None` if the edit names no day in another zone, or if `event` does not have the old zone.
    pub(crate) fn rename_in(
        &self,
        event: &CalendarEvent,
        edited: &CalendarEvent,
    ) -> Option<CalendarEvent> {
        self.ids().next()?;
        if event.time_zone != self.old_zone {
            return None;
        }
        let mut event = event.clone();
        event.time_zone.clone_from(&edited.time_zone);
        let Some(mut days) = event.recurrence_overrides.take() else {
            return Some(event);
        };
        for (id, own) in &mut days {
            self.keep_instant(id, own, self.added.contains_key(id));
        }
        event.recurrence_overrides = Some(self.rename(days));
        Some(event)
    }

    /// Writes the start of the day `id` in full, because its id and the zone of the series change.
    fn keep_instant(&self, id: &str, own: &mut Value, is_added: bool) {
        let own = own.as_object_mut();
        let Some(own) = own.filter(|own| !own.contains_key("excluded")) else {
            return;
        };
        // An additional occurrence with no change of its own starts at its id.
        if is_added && !own.is_empty() && !own.contains_key(START) {
            own.insert(START.to_owned(), json!(id));
        }
        // A start with no zone is in the zone of the series.
        if own.contains_key(START) && !own.contains_key(TIME_ZONE) {
            own.insert(TIME_ZONE.to_owned(), json!(self.old_zone));
        }
    }

    /// Removes the time of each regular day of `edited` that only repeats the time in `was`.
    pub(crate) fn drop_old_times(&self, edited: &mut CalendarEvent, was: &CalendarEvent) {
        let [old, new] = [was, &*edited].map(Kind::of);
        let Some(time) = edited.start.as_deref().and_then(time_of).map(str::to_owned) else {
            return;
        };
        let Some(days) = &mut edited.recurrence_overrides else {
            return;
        };
        for (old_id, id) in &self.regular {
            if let Some(Value::Object(own)) = days.get_mut(id) {
                follow_series(own, [id, old_id], &old, &new, &time);
            }
        }
    }

    /// Gives each day of `edited` that is as in `was` its value in `now`, the event of the server.
    ///
    /// The days of `was` and `now` have their new ids. Another client can have deleted or reset
    /// a day.
    pub(crate) fn keep_newer(&self, edited: &mut CalendarEvent, [was, now]: [&CalendarEvent; 2]) {
        let Some(days) = &mut edited.recurrence_overrides else {
            return;
        };
        for (_, id) in self.ids() {
            if days.get(id).is_none_or(|own| day_in(was, id) != Some(own)) {
                continue;
            }
            match day_in(now, id) {
                Some(own) => days.insert(id.clone(), own.clone()),
                None => days.remove(id),
            };
        }
    }
}

/// The change of the occurrence `id` in `event`.
fn day_in<'a>(event: &'a CalendarEvent, id: &str) -> Option<&'a Value> {
    event.recurrence_overrides.as_ref()?.get(id)
}

/// Removes the time of the day `ids` from `own` if it only repeats the old time of the series.
///
/// A day at its own time keeps it, but a series of whole days has no times.
fn follow_series(
    own: &mut Map<String, Value>,
    ids: [&String; 2],
    old: &Kind,
    new: &Kind,
    new_time: &str,
) {
    let has_other_unit = old.is_all_day != new.is_all_day;
    if new.is_all_day
        && let Some(length) = own.get("duration").and_then(Value::as_str)
        && length.contains('T')
    {
        own.remove("duration");
    }
    let Some(start) = own.get(START).and_then(Value::as_str) else {
        return;
    };
    let zone = own.get(TIME_ZONE).and_then(Value::as_str);
    let has_old_zone = zone.is_none() || zone == old.zone.as_deref();
    let day = |start: &str| start.split('T').next().map(str::to_owned);
    let is_same_day = has_other_unit && day(start) == day(ids[1]);
    if is_same_day || has_old_zone && ids.iter().any(|id| *id == start) {
        own.remove(START);
        own.remove(TIME_ZONE);
    } else if has_other_unit {
        let start = at_time(start, new_time);
        own.insert(START.to_owned(), json!(start));
        own.remove(TIME_ZONE);
    }
}

/// The parts of each rule of the series in `text`.
pub(crate) fn rule_lines(text: &str) -> Vec<BTreeSet<String>> {
    let lines = series_lines(text).unwrap_or_default().into_iter();
    let rules = lines.filter(|line| is_line_of(line, "RRULE"));
    let parts = |line: String| {
        let rule = line.split_once(':').map_or("", |(_, rule)| rule.trim_end());
        rule.split(';').map(str::to_owned).collect()
    };
    rules.map(parts).collect()
}

/// Whether the rule of `event` ends at the time of its start, because the editor wrote this end.
///
/// `text` is the text of `event`. An end that is a date and a time is older than "all day".
fn has_end_at_start(event: &CalendarEvent, text: &str) -> bool {
    let until = event.recurrence_rule.as_ref();
    let until = until.and_then(|rule| time_of(rule.until.as_deref()?));
    let is_at_start = until.is_some() && until == event.start.as_deref().and_then(time_of);
    let mut rules = own_lines(text).into_iter();
    let rule = rules.find(|line| is_line_of(line, "RRULE"));
    let end = rule.and_then(|rule| Some(rule.split_once("UNTIL=")?.1.to_owned()));
    let end = end.as_deref().and_then(|end| end.split(';').next());
    let is_day = end.is_some_and(|end| !end.contains('T'));
    is_at_start && (event.show_without_time != Some(true) || is_day)
}

/// The last possible start of `event` before its end `until`.
pub(crate) fn last_day(until: &str, event: &CalendarEvent) -> Option<String> {
    let start = time_of(event.start.as_deref()?)?;
    let last = at_time(until, start);
    if start <= time_of(until)? {
        return Some(last);
    }
    let last: DateTime = last.parse().ok()?;
    Some(last.checked_sub(1.day()).ok()?.to_string())
}

/// The number of days from the day of `from` to the day of `to`.
fn days_between(from: &str, to: &str) -> Option<i32> {
    let day = |start: &str| Some(start.parse::<DateTime>().ok()?.date());
    Some(day(from)?.until(day(to)?).ok()?.get_days())
}

/// The local time `local` of the zone `from` as a local time of the zone `to`.
///
/// EDS writes a day that the user deletes offline in UTC, also if the series has no zone. Thus no
/// zone is UTC here. `None` if a zone has a definition of its own.
pub(crate) fn in_zone(local: &str, from: Option<&str>, to: Option<&str>) -> Option<String> {
    let zone = |name: &str| {
        let new_name = || TimeZone::get(new_zone_name(name)?).ok();
        TimeZone::get(name).ok().or_else(new_name)
    };
    let zone = |name: Option<&str>| name.map_or(Some(TimeZone::UTC), zone);
    let (from, to) = (zone(from)?, zone(to)?);
    let instant = from.to_timestamp(local.parse().ok()?).ok()?;
    Some(to.to_datetime(instant).to_string())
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
    let gone = held.keys().filter(|id| !days.contains_key(*id));
    patch.extend(gone.map(|id| (path_of(id), Value::Null)));
    let new = days
        .into_iter()
        .filter(|(id, own)| held.get(id) != Some(own));
    patch.extend(new.map(|(id, own)| (path_of(&id), own)));
}

/// The text of the occurrence `edited` with the days of the new series at its new time.
///
/// For "this and future", EDS makes a new series of this text, and copies the deleted days and the
/// end of the rule. `rows` has the texts of the old series and its occurrences, and `base` its
/// version on the server. `None` means "no change".
pub fn part_at_new_time<'a>(
    edited: &str,
    rows: impl IntoIterator<Item = &'a str> + Clone,
    base: Option<&str>,
) -> Option<String> {
    let current = base.and_then(|base| with_current_days(edited, rows.clone(), base));
    part_at_time_of_start(current.as_deref().unwrap_or(edited), rows).or(current)
}

/// The text `edited` with its deleted days at the time that the series in `rows` has now.
///
/// Offline, the user can have moved the series since its version `base`.
fn with_current_days<'a>(
    edited: &str,
    rows: impl IntoIterator<Item = &'a str>,
    base: &str,
) -> Option<String> {
    let is_day = |line: &String| RULES[1..].iter().any(|name| is_line_of(line, name));
    let (days, mut lines): (Vec<_>, Vec<_>) = own_lines(edited).into_iter().partition(is_day);
    let mut series = rows.into_iter().find_map(series_lines)?;
    series.retain(|line| !is_day(line) && !line.starts_with("BEGIN:"));
    series.extend(days);
    let new = own_lines(&series_at_new_time(&as_event(&series), base)?);
    lines.splice(0..0, new.into_iter().filter(is_day));
    Some(as_event(&lines))
}

/// The second step of [`part_at_new_time`]: the change of the start in `edited`.
fn part_at_time_of_start<'a>(
    edited: &str,
    rows: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let mut rows = rows.into_iter();
    let series = rows.find_map(series_lines);
    let lines = own_lines(edited);
    let at = |name: &str| lines.iter().position(|line| is_line_of(line, name));
    let mut shown = lines.clone();
    let id = &lines[at("RECURRENCE-ID")?];
    let old_start = || id.replacen("RECURRENCE-ID", "DTSTART", 1);
    let series = series.unwrap_or_default();
    shown[at("DTSTART")?] = start_in_old_zone(id, &series).unwrap_or_else(old_start);
    let (mut was, mut now) = (event_of(&shown)?, event_of(&lines)?);
    // The rule of the editor can name the new day.
    let series = event_of(&series);
    let has_same_rule = series.as_ref().is_some_and(|series| {
        series.recurrence_rule == now.recurrence_rule || has_same_rule_and_last_day(series, &now)
    });
    if let (Some(rule), Some(old)) = (
        &mut was.recurrence_rule,
        series.and_then(|series| series.recurrence_rule),
    ) && rule.frequency == old.frequency
    {
        let end = (rule.count, rule.until.take());
        *rule = old;
        (rule.count, rule.until) = end;
    }
    let is_other_day = is_on_other_days(&was, &now);
    let mut patch = Map::from_iter([(START.to_owned(), json!(now.start))]);
    if Kind::of(&was) == Kind::of(&now) && !is_other_day {
        move_days_with_start(&mut patch, &was, None, [&was, &now], None);
    } else {
        patch.insert(TIME_ZONE.to_owned(), json!(now.time_zone));
        patch.insert(ALL_DAY.to_owned(), json!(now.show_without_time));
        patch.insert(OVERRIDES.to_owned(), json!(now.recurrence_overrides));
        move_days_to_other_kind(
            &mut patch,
            &was,
            None,
            [&was, &now],
            [edited, edited],
            &BTreeSet::new(),
        );
    }
    let is_other_kind = Kind::of(&was) != Kind::of(&now);
    let is_moved = |property: &str| patch.keys().any(|path| path.starts_with(property));
    // The lines of the days name the old kind, also if the ids stay equal.
    let has_new_days = is_moved(OVERRIDES) || is_other_kind && was.recurrence_overrides.is_some();
    let has_new_end = if is_other_day {
        is_moved(RULE) && has_same_rule
    } else {
        is_moved(RULE) && !has_end_at_start(&now, edited)
    };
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
    Some(with_rules_of(lines, &now, has_new_end, has_new_days))
}

/// The start line of the occurrence `id` in the time zone of its series with the lines `series`.
///
/// Evolution writes the line `id` in UTC. The days of the series are at one time of the day only in
/// their own zone. `None` if `id` is not in UTC, or if the series has no known zone.
fn start_in_old_zone(id: &str, series: &[String]) -> Option<String> {
    let id: DateTime = id
        .trim_end()
        .rsplit_once(':')?
        .1
        .strip_suffix('Z')?
        .parse()
        .ok()?;
    let start = series.iter().find(|line| is_line_of(line, "DTSTART"))?;
    let (name, _) = start
        .rsplit_once(':')
        .filter(|(name, _)| name.contains(';'))?;
    let zone = event_of(series)?.time_zone?;
    let local: DateTime = in_zone(&id.to_string(), None, Some(&zone))?.parse().ok()?;
    Some(format!("{name}:{}\r\n", local.strftime("%Y%m%dT%H%M%S")))
}

/// The time of the day of each regular occurrence, or `None` if they have no common one.
fn time_of_days(event: &CalendarEvent) -> Option<&str> {
    one_time_of(event).filter(|_| event.show_without_time != Some(true))
}

/// [`time_of_days`], or midnight for a series of whole days.
pub(crate) fn one_time_of(event: &CalendarEvent) -> Option<&str> {
    let rule = event.recurrence_rule.as_ref()?;
    let is_daily = !["hourly", "minutely", "secondly"].contains(&rule.frequency.as_str());
    let parts = [&rule.by_hour, &rule.by_minute, &rule.by_second];
    let has_one_time = is_daily && parts.iter().all(|part| part.is_none());
    time_of(event.start.as_deref()?).filter(|_| has_one_time)
}

/// The time of a local date and time.
pub(crate) fn time_of(start: &str) -> Option<&str> {
    start.split_once('T').map(|(_, time)| time)
}

/// The day of `id` at `time`.
pub(crate) fn at_time(id: &str, time: &str) -> String {
    format!("{}T{time}", id.split('T').next().unwrap_or(id))
}

/// The id of `day`, which has the kind `kind`, in a series of the kind `series`.
pub(crate) fn id_in(day: &CalendarEvent, kind: &Kind, series: &Kind) -> Option<String> {
    let id = day.start.as_deref()?;
    if kind == series || kind.zone.is_none() {
        return Some(id.to_owned());
    }
    in_zone(id, kind.zone.as_deref(), series.zone.as_deref())
}

/// The ids that the additional occurrences in `text` have in a series of the kind `series`.
fn added_days(text: &str, series: &Kind) -> BTreeSet<String> {
    ids_in_lines(text, &["RDATE"], series)
}

/// The ids that the days in the lines `names` of `text` have in a series of the kind `series`.
pub(crate) fn ids_in_lines(text: &str, names: &[&str], series: &Kind) -> BTreeSet<String> {
    let days = days_in_lines(text, names).into_iter();
    days.filter_map(|day| id_in(&day, &Kind::of(&day), series).or(day.start))
        .collect()
}

/// The start of an event and the times that its rule gives.
pub(crate) struct RegularDays<'a> {
    start: Option<&'a str>,
    of_rule: RuleOccurrences<'a>,
}

impl<'a> RegularDays<'a> {
    pub(crate) fn of(event: &'a CalendarEvent) -> Self {
        Self {
            start: event.start.as_deref(),
            of_rule: RuleOccurrences::of(event),
        }
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.start == Some(id) || self.of_rule.contains(id)
    }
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
pub(crate) fn overrides_after(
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

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn the_old_zone_is_the_one_of_the_series_and_not_of_a_changed_day() {
        let day = "BEGIN:VEVENT\r\nRECURRENCE-ID;TZID=Europe/Berlin:20261231T100000\r\n\
                   DTSTART;TZID=Asia/Tokyo:20261231T100000\r\nEND:VEVENT\r\n";
        let series = "BEGIN:VEVENT\r\nDTSTART;TZID=Europe/Berlin:20261228T100000\r\n\
                      RRULE:FREQ=DAILY\r\nEND:VEVENT\r\n";
        let series = [day, series].into_iter().find_map(series_lines).unwrap();
        let start = start_in_old_zone("RECURRENCE-ID:20270405T080000Z\r\n", &series);
        let wanted = "DTSTART;TZID=Europe/Berlin:20270405T100000\r\n";
        assert_eq!(start.as_deref(), Some(wanted));
    }

    #[test]
    fn a_save_does_not_read_the_rule_again_for_each_day() {
        let lines = [
            "DTSTART;TZID=Europe/Berlin:20080107T100000\r\n",
            "RRULE:FREQ=DAILY\r\n",
        ];
        let days = (0..60).map(|day| {
            let start = DateTime::constant(2026, 2, 1, 10, 0, 0, 0);
            let day = start.checked_add(day.days()).unwrap();
            let day = day.strftime("%Y%m%dT%H%M%S");
            format!("EXDATE;TZID=Europe/Berlin:{day}\r\n")
        });
        let days: String = days.collect();
        let text = format!("BEGIN:VEVENT\r\n{}{days}END:VEVENT\r\n", lines.concat());
        let event = event_of(&own_lines(&text)).unwrap();
        assert_eq!(event.recurrence_overrides.as_ref().unwrap().len(), 60);

        let now = Instant::now();
        assert!(RuleOccurrences::of(&event).contains("2026-02-01T10:00:00"));
        let one_time = now.elapsed();
        let mut patch = Map::from_iter([("title".to_owned(), json!("new"))]);
        let now = Instant::now();
        move_days_with_start(&mut patch, &event, None, [&event; 2], Some([&text; 2]));
        let save = now.elapsed();
        assert_eq!(patch.len(), 1);
        assert!(save < 20 * one_time, "{save:?}, one time: {one_time:?}");
    }

    /// The deleted days after a move from `before` to `after`, with `day` as the deleted day.
    fn deleted([before, after, day]: [&str; 3], id: &str, rule: &str) -> Vec<String> {
        let lines = |start: &str| [format!("DTSTART{start}\r\n"), format!("RRULE:{rule}\r\n")];
        let [was, edited] = [before, after].map(|start| event_of(&lines(start)).unwrap());
        let lines = lines(after).concat();
        let text = format!("BEGIN:VEVENT\r\n{lines}EXDATE{day}\r\nEND:VEVENT\r\n");
        let mut patch = Map::from_iter([(path_of(id), json!({"excluded": true}))]);
        name_days_after_moves(&mut patch, [&was, &edited], &text);
        patch.into_iter().map(|(path, _)| path).collect()
    }

    #[test]
    fn a_day_from_before_the_moves_stays_for_the_next_step() {
        // A row from an older version still has the day in UTC.
        let days = [
            ";TZID=Pacific/Auckland:20261228T100000",
            ";TZID=Europe/Berlin:20261228T140000",
            ":20261228T210000Z",
        ];
        let id = "2026-12-28T22:00:00";
        assert_eq!(deleted(days, id, "FREQ=DAILY"), [path_of(id)]);
    }

    /// Neither series has the day. In UTC, its date is the one of the day before.
    #[test]
    fn a_day_in_utc_after_the_end_goes_to_no_other_day() {
        let start = ";TZID=Pacific/Auckland:20261228T100000";
        let id = "2026-12-30T10:00:00";
        let days = [start, start, ":20261229T210000Z"];
        assert_eq!(deleted(days, id, "FREQ=DAILY;COUNT=2"), [path_of(id)]);
    }

    #[test]
    fn a_day_that_the_new_series_does_not_have_stays() {
        let days = [
            ";TZID=Europe/Berlin:20261228T100000",
            ";TZID=Europe/Berlin:20261228T140000",
            ";TZID=Asia/Tokyo:20261229T100000",
        ];
        let id = "2026-12-29T02:00:00";
        assert_eq!(deleted(days, id, "FREQ=WEEKLY"), [path_of(id)]);
        assert_eq!(
            deleted(days, id, "FREQ=DAILY"),
            [path_of("2026-12-29T14:00:00")]
        );
    }

    #[test]
    fn a_weekly_series_goes_to_another_day_with_its_start() {
        // 2026-12-28 is a Monday.
        let series = |start: &str, rule: &str| {
            let start = format!("DTSTART:202612{start}T100000\r\n");
            event_of(&[start, format!("RRULE:FREQ={rule}\r\n")]).unwrap()
        };
        let weekly = "WEEKLY;COUNT=6";
        for (was, now, new_rule, days) in [
            (weekly, "29", weekly, Some(1)),
            (weekly, "27", weekly, Some(-1)),
            (weekly, "14", weekly, Some(0)),
            ("WEEKLY;BYDAY=MO", "29", "WEEKLY;BYDAY=TU", Some(1)),
            ("WEEKLY;BYDAY=MO", "29", "WEEKLY;BYDAY=MO", None),
            ("WEEKLY;BYDAY=MO,WE", "29", "WEEKLY;BYDAY=TU,TH", Some(1)),
            ("WEEKLY;BYDAY=MO,WE", "27", "WEEKLY;BYDAY=TU,SU", Some(-1)),
            // Wednesday can be the same day as before, or the one that was Monday.
            ("WEEKLY;BYDAY=MO,WE", "30", "WEEKLY;BYDAY=WE,FR", None),
            ("WEEKLY;BYDAY=MO,WE", "29", "WEEKLY;BYDAY=TU,FR", None),
            ("WEEKLY;BYDAY=MO,WE", "15", "WEEKLY;BYDAY=TU,TH", Some(-6)),
            // The rule does not name the day of the start.
            ("WEEKLY;BYDAY=TU,TH", "29", "WEEKLY;BYDAY=WE,FR", None),
            (
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                "29",
                "WEEKLY;INTERVAL=2;BYDAY=TU,TH",
                Some(1),
            ),
            ("DAILY", "29", "DAILY", None),
            (weekly, "29", "DAILY", None),
            ("WEEKLY;INTERVAL=2", "14", "WEEKLY;INTERVAL=2", Some(0)),
            ("WEEKLY;INTERVAL=2", "21", "WEEKLY;INTERVAL=2", Some(-7)),
            ("WEEKLY;INTERVAL=2", "20", "WEEKLY;INTERVAL=2", Some(-8)),
            ("WEEKLY;INTERVAL=2", "21", "WEEKLY", Some(0)),
            ("DAILY;INTERVAL=7", "31", "WEEKLY", Some(3)),
            // This rule is not valid, but a client can send it.
            ("WEEKLY;INTERVAL=0", "29", "WEEKLY;INTERVAL=0", None),
            (
                "WEEKLY;INTERVAL=0;BYDAY=MO,WE",
                "29",
                "WEEKLY;INTERVAL=0;BYDAY=TU,TH",
                None,
            ),
            ("DAILY;INTERVAL=2", "31", "WEEKLY", None),
            ("DAILY;INTERVAL=2", "31", "DAILY;INTERVAL=2", Some(1)),
            ("DAILY;INTERVAL=2", "30", "DAILY;INTERVAL=2", Some(0)),
            (
                "DAILY;INTERVAL=2;BYDAY=MO",
                "31",
                "DAILY;INTERVAL=2;BYDAY=MO",
                None,
            ),
        ] {
            let (was, now) = (series("28", was), series(now, new_rule));
            let start = now.start.clone().unwrap();
            assert_eq!(
                shift_of_rule(&was, &start, &now),
                days.map(DayShift::Days),
                "{now:?}"
            );
        }
    }

    #[test]
    fn a_monthly_or_yearly_series_goes_to_another_day_with_its_start() {
        let series = |start: &str, rule: &str| {
            let start = format!("DTSTART;VALUE=DATE:{start}\r\n");
            event_of(&[start, format!("RRULE:FREQ={rule}\r\n")]).unwrap()
        };
        type Days = &'static [[&'static str; 2]];
        // The rule, the start, the new rule and the new start. Then some old and new days.
        let cases: [(&str, u32, &str, u32, Days); 25] = [
            (
                "MONTHLY",
                20261228,
                "MONTHLY",
                20261229,
                &[["2027-01-28", "2027-01-29"]],
            ),
            (
                "MONTHLY",
                20261228,
                "MONTHLY",
                20270102,
                &[["2027-01-28", "2027-02-02"]],
            ),
            (
                "MONTHLY",
                20270102,
                "MONTHLY",
                20261228,
                &[["2027-03-02", "2027-02-28"]],
            ),
            // The first day is also one month later.
            (
                "MONTHLY",
                20261228,
                "MONTHLY",
                20270129,
                &[["2027-03-28", "2027-03-29"]],
            ),
            (
                "MONTHLY",
                20261228,
                "MONTHLY",
                20270128,
                &[["2027-03-28", "2027-03-28"]],
            ),
            (
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                20261228,
                "WEEKLY;INTERVAL=2;BYDAY=TU,TH",
                20261229,
                &[["2026-12-30", "2026-12-31"], ["2027-01-11", "2027-01-12"]],
            ),
            (
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                20261228,
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                20261221,
                &[["2027-01-11", "2027-01-04"]],
            ),
            (
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                20261228,
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                20261214,
                &[["2027-01-11", "2027-01-11"]],
            ),
            // Sunday is in the week before, or in the same week if a week starts on Sunday.
            (
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                20261228,
                "WEEKLY;INTERVAL=2;BYDAY=TU,SU",
                20261227,
                &[],
            ),
            (
                "WEEKLY;INTERVAL=2;WKST=SU;BYDAY=MO,WE",
                20261228,
                "WEEKLY;INTERVAL=2;WKST=SU;BYDAY=TU,SU",
                20261227,
                &[["2026-12-30", "2026-12-29"]],
            ),
            (
                "WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                20261228,
                "WEEKLY;INTERVAL=3;BYDAY=TU,TH",
                20261229,
                &[],
            ),
            // February has no day 30. A last day between two occurrences stays between them.
            (
                "MONTHLY",
                20261228,
                "MONTHLY",
                20261230,
                &[
                    ["2027-02-28", "2027-02-28"],
                    ["2027-03-27", "2027-02-28"],
                    ["2027-03-29", "2027-03-30"],
                ],
            ),
            (
                "MONTHLY;BYMONTHDAY=-1",
                20261231,
                "MONTHLY;BYMONTHDAY=-2",
                20261230,
                &[["2027-02-28", "2027-02-27"]],
            ),
            (
                "MONTHLY;BYDAY=3TU",
                20261215,
                "MONTHLY;BYDAY=WE;BYSETPOS=2",
                20261209,
                &[["2027-01-19", "2027-01-13"], ["2027-06-15", "2027-06-09"]],
            ),
            // Every three months, one month later.
            (
                "MONTHLY;INTERVAL=3",
                20261228,
                "MONTHLY;INTERVAL=3",
                20270128,
                &[["2027-03-28", "2027-04-28"]],
            ),
            (
                "YEARLY",
                20261228,
                "YEARLY",
                20270102,
                &[["2028-12-28", "2029-01-02"]],
            ),
            (
                "YEARLY",
                20261228,
                "YEARLY",
                20271229,
                &[["2028-12-28", "2028-12-29"]],
            ),
            (
                "YEARLY;BYMONTH=12;BYDAY=-1MO",
                20261228,
                "YEARLY;BYMONTH=11;BYMONTHDAY=5",
                20261105,
                &[["2027-12-27", "2027-11-05"]],
            ),
            // February has no 31st day from its end.
            (
                "MONTHLY;BYMONTHDAY=2",
                20261202,
                "MONTHLY;BYMONTHDAY=-31",
                20261201,
                &[["2027-02-02", "2027-02-01"]],
            ),
            ("MONTHLY", 20261228, "YEARLY", 20261229, &[]),
            (
                "YEARLY;BYMONTH=2;BYMONTHDAY=28",
                20261228,
                "YEARLY;BYMONTH=2;BYMONTHDAY=27",
                20261227,
                &[],
            ),
            // The rule names the old day, or more days than the one of the start.
            (
                "MONTHLY;BYMONTHDAY=28",
                20261228,
                "MONTHLY;BYMONTHDAY=28",
                20261229,
                &[],
            ),
            (
                "MONTHLY;BYMONTHDAY=5,28",
                20261228,
                "MONTHLY;BYMONTHDAY=6,29",
                20261229,
                &[],
            ),
            (
                "MONTHLY;BYDAY=MO",
                20261228,
                "MONTHLY;BYDAY=TU",
                20261229,
                &[],
            ),
            (
                "YEARLY;BYMONTHDAY=28",
                20261228,
                "YEARLY;BYMONTHDAY=29",
                20261229,
                &[],
            ),
        ];
        for (old_rule, old, new_rule, new, days) in cases {
            let name = format!("{old_rule} {old} {new_rule} {new}");
            let (was, now) = (
                series(&old.to_string(), old_rule),
                series(&new.to_string(), new_rule),
            );
            let start = now.start.clone().unwrap();
            let shift = shift_of_rule(&was, &start, &now);
            assert_eq!(shift.is_some(), !days.is_empty(), "{name}: {shift:?}");
            let has_moved = days.iter().any(|[old, new]| old != new);
            assert_eq!(is_on_other_days(&was, &now), has_moved, "{name}");
            for [old, new] in days {
                let moved = new_id(&format!("{old}T00:00:00"), &start, shift.unwrap());
                assert_eq!(moved, format!("{new}T00:00:00"), "{name}: {old}");
                let before = new_id(&moved, &start, shift.unwrap().back());
                let is_day = |day: &str| RegularDays::of(&was).contains(&format!("{day}T00:00:00"));
                assert_eq!(before.starts_with(old), is_day(old), "{name}: {before}");
            }
        }
    }
}
