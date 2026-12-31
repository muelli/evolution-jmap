// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Finds a recurrence rule that a calendar program cannot expand in a useful time.
//!
//! libical and EDS make each occurrence of a rule, from the start on, one after the other.
//! An event for each second with a large `COUNT` stops them for days.

use jmap_proto::calendars::RecurrenceRule;

use crate::event::{
    Ends, WEEKDAYS, Zoned, instant, rrule_to_rule, rule_to_rrule, to_ical_date_time,
};

/// The number of occurrences that a reader makes at most. EDS needs about 1 s for them.
const MAX_OCCURRENCES: u64 = 200_000;

/// The number of hours or minutes that a reader tries at most. EDS needs about 1 s.
const MAX_STEPS: u64 = 1_000_000;

/// The number of times in one day that a rule by the day or longer can name.
///
/// Some readers make all times of one period, up to a year, before they count them.
const MAX_TIMES_IN_A_DAY: u64 = 100;

const DAY: u64 = 86_400;
const WEEK: u64 = 7 * DAY;

/// The part of a series with no `COUNT` that counts: 10 years.
const WINDOW: u64 = 3_653 * DAY;

/// Tells whether `rule`, as an `RRULE`, has too many occurrences after `start`.
///
/// The answer is also `true` if a reader can search for a very long time for the next one.
pub(crate) fn is_too_large(start: &str, rule: &RecurrenceRule) -> bool {
    let local = Ends::In(Zoned::named(None));
    // The `RRULE` leaves out each part that iCalendar does not have.
    let rule = rule_to_rrule(rule, local, false).and_then(|text| rrule_to_rule(&text, local));
    let (Some(start), Some(rule)) = (to_ical_date_time(start).as_deref().and_then(instant), rule)
    else {
        return false;
    };
    let unit = match rule.frequency.to_ascii_lowercase().as_str() {
        "hourly" => 3_600,
        "minutely" => 60,
        // EDS makes all seconds of a year to store one such event, also for a `COUNT` of 1.
        "secondly" => return true,
        _ => {
            let times = [&rule.by_hour, &rule.by_minute, &rule.by_second].map(length);
            let times = times.into_iter().fold(1, u64::saturating_mul);
            let occurrences = match rule.count {
                Some(count) => count.into(),
                None => times.saturating_mul(window(start, &rule) / DAY),
            };
            return times > MAX_TIMES_IN_A_DAY || occurrences > MAX_OCCURRENCES;
        }
    };
    let names_dates = rule.by_month.is_some()
        || rule.by_month_day.is_some()
        || rule.by_year_day.is_some()
        || rule.by_set_position.is_some();
    // libical then tries more hours or minutes than the interval of the rule asks for.
    let names_own_unit = match unit {
        60 => rule.by_minute.is_some(),
        _ => rule.by_hour.is_some() && rule.interval.is_some_and(|hours| hours > 24),
    };
    let names_too_much = length(&rule.by_second) > 1
        || length(&rule.by_hour) > 24
        || length(&rule.by_minute) > 60
        || rule.by_day.as_ref().is_some_and(|days| days.len() > 7);
    names_dates || names_own_unit || names_too_much || is_too_large_in_a_day(start, unit, &rule)
}

/// [`is_too_large`] for a rule that repeats each `unit` seconds and names no dates.
fn is_too_large_in_a_day(start: i64, unit: u64, rule: &RecurrenceRule) -> bool {
    let step = unit.saturating_mul(rule.interval.unwrap_or(1).into());
    // 1970-01-01 is a Thursday, and the first weekday of `WEEKDAYS` is Monday.
    let second_of_week = start.rem_euclid(WEEK as i64) as u64 + 3 * DAY;
    let names = |list: &Option<Vec<u32>>, value: u64| {
        let mut values = list.iter().flatten();
        list.is_none() || values.any(|one| u64::from(*one) == value)
    };
    let selects = |second: u64| {
        let weekday = WEEKDAYS[(second / DAY) as usize];
        let mut days = rule.by_day.iter().flatten();
        (rule.by_day.is_none() || days.any(|day| day.day.eq_ignore_ascii_case(weekday)))
            && names(&rule.by_hour, second / 3_600 % 24)
    };
    // An hour has each minute of the list. A rule by the minute has no list here.
    let expanded = length(&rule.by_minute);

    // The selected steps repeat after this number of steps.
    let cycle = WEEK / greatest_common_divisor(step, WEEK);
    let selected = (0..cycle)
        .filter(|index| selects((second_of_week + index * (step % WEEK)) % WEEK))
        .count() as u64;
    if selected == 0 {
        return true;
    }
    let (occurrences, steps) = match rule.count {
        Some(count) => {
            let periods = u64::from(count) / expanded;
            (count.into(), periods.saturating_mul(cycle) / selected)
        }
        None => {
            let steps = window(start, rule) / step;
            let periods = steps.saturating_mul(selected) / cycle;
            (periods.saturating_mul(expanded), steps)
        }
    };
    // EDS looks at each year up to the last occurrence, and at each minute of it.
    let is_too_long = steps.saturating_mul(step) > 2 * WINDOW;
    occurrences > MAX_OCCURRENCES || steps > MAX_STEPS || is_too_long
}

/// The seconds from `start` to the end of a rule with no `COUNT`, at most [`WINDOW`].
fn window(start: i64, rule: &RecurrenceRule) -> u64 {
    let until = rule.until.as_deref().and_then(to_ical_date_time);
    let until = until.as_deref().and_then(instant);
    until.map_or(WINDOW, |until| {
        u64::try_from(until.saturating_sub(start)).map_or(0, |time| time.min(WINDOW))
    })
}

/// The number of values that a list names, or 1 for no list.
fn length(list: &Option<Vec<u32>>) -> u64 {
    list.as_ref().map_or(1, |values| values.len().max(1) as u64)
}

fn greatest_common_divisor(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        greatest_common_divisor(b, a % b)
    }
}
