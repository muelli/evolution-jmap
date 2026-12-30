// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! UTC offsets of an IANA time zone, for an `UNTIL` in UTC (RFC 5545 §3.3.10), and the IANA
//! time zone for given UTC offsets.
//!
//! The data comes from the zoneinfo files of the system, as for libical.
//! The drawing side has only the name of the zone. The reading side uses this
//! data when the document has no `VTIMEZONE`.

use std::collections::HashMap;
use std::sync::LazyLock;

use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{Timestamp, ToSpan};

use crate::event::WINDOWS_TIME_ZONES;

/// Parses a LocalDateTime and ignores a fraction of a second.
fn civil(local: &str) -> Option<DateTime> {
    local.get(..19)?.parse().ok()
}

/// The current name for each old name of a time zone, such as `Asia/Calcutta`.
static NEW_NAMES: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    let source = std::fs::read_to_string("/usr/share/zoneinfo/tzdata.zi").unwrap_or_default();
    let link = |line: &str| {
        let (new, old) = line.strip_prefix("L ")?.split_once(' ')?;
        Some((old.to_owned(), new.to_owned()))
    };
    source.lines().filter_map(link).collect()
});

/// Returns the current name of the time zone with the old name `name`.
///
/// The result is `None` for a current or an unknown name, or if the system has no `tzdata.zi`.
pub fn new_zone_name(name: &str) -> Option<&'static str> {
    NEW_NAMES.get(name).map(String::as_str)
}

/// Returns the zone `name`. The system can have the file of an old name in an additional package.
fn zone_of(name: &str) -> Option<TimeZone> {
    let new_name = || TimeZone::get(new_zone_name(name)?).ok();
    TimeZone::get(name).ok().or_else(new_name)
}

/// Returns the offset of zone `name` at the UTC instant `utc` (written without `Z`).
pub(crate) fn offset_at(name: &str, utc: &str) -> Option<i64> {
    let zone = zone_of(name)?;
    let instant = TimeZone::UTC.to_timestamp(civil(utc)?).ok()?;
    Some(i64::from(zone.to_offset(instant).seconds()))
}

/// Returns the offset that turns the local time `local` of zone `name` into UTC.
///
/// A repeated local time takes the smaller offset, which gives the later instant.
/// A skipped local time takes the offset before the gap (RFC 5545 §3.3.5).
pub(crate) fn offset_of_local(name: &str, local: &str) -> Option<i64> {
    let zone = zone_of(name)?;
    let offset = match zone.to_ambiguous_timestamp(civil(local)?).offset() {
        AmbiguousOffset::Unambiguous { offset } => offset,
        AmbiguousOffset::Gap { before, .. } => before,
        AmbiguousOffset::Fold { before, after } => before.min(after),
    };
    Some(i64::from(offset.seconds()))
}

/// Returns true if `name` is an IANA time zone for an event at the local time `start`.
///
/// `offset` gives the UTC offset of a local time in the definition of the document. For a current
/// name or a name with a region, only the name counts. A definition can be incomplete, and on some
/// systems `Europe/Stockholm` is also an old name. Some programs use a short old name for a
/// different zone, for example `EST` for the time of New York. Such a name is thus correct only if
/// the definition agrees in the year after `start`, or from today for an event in the past.
pub(crate) fn is_correct_name(
    name: &str,
    offset: impl Fn(&str) -> Option<i64>,
    start: Option<&str>,
) -> bool {
    if name.contains('/') || new_zone_name(name).is_none() {
        return zone_of(name).is_some();
    }
    let Some(start) = start.and_then(civil) else {
        return true;
    };
    let today = TimeZone::UTC.to_datetime(Timestamp::now()).date();
    let first = start.max(today.to_datetime(start.time()));
    let weeks = (0..=366).step_by(7).filter_map(|day: i32| {
        let local = first.checked_add(day.days()).ok()?;
        Some((local, offset(&local.to_string())?))
    });
    has_offsets(name, &weeks.collect::<Vec<_>>())
}

/// The IANA time zone that has the same UTC offsets as `offset` at the time of day of `start`.
///
/// `offset` gives the UTC offset of a local time. The offsets must be equal on each day for five
/// years if the event `repeats`, or else for one year. If no time zone does, one year or the
/// start alone is sufficient. For a series that did not end before today, the same number of
/// years from today must also be equal, because the rules of a country can change. The time zone
/// `preferred` comes before all others.
///
/// A document often has only the rules of today, also for an old series. If no time zone is equal
/// at the start, one that is equal from today is sufficient. In the five years after the start,
/// up to one eighth of its weeks can then be different.
pub(crate) fn equivalent(
    offset: impl Fn(&str) -> Option<i64>,
    start: &str,
    repeats: bool,
    until: Option<&str>,
    preferred: Option<&str>,
) -> Option<String> {
    const YEAR: i32 = 366;
    let start = civil(start)?;
    let today = TimeZone::UTC.to_datetime(Timestamp::now()).date();
    let today = today.to_datetime(start.time());
    let ended = until.and_then(civil).is_some_and(|until| until < today);
    let mut firsts = vec![start];
    if repeats && !ended && start < today {
        firsts.push(today);
    }
    // Cuba often has the rules of New York, but a document seldom means Cuba.
    let main = WINDOWS_TIME_ZONES.iter().map(|(_, name)| *name);
    let (cuba, main): (Vec<_>, Vec<_>) = main.partition(|name| *name == "America/Havana");
    let first = preferred.into_iter().chain(main).chain(cuba);
    let mut names: Vec<String> = first.map(str::to_owned).collect();
    let mut others: Vec<String> = jiff::tz::db()
        .available()
        .map(|name| name.to_string())
        .collect();
    others.retain(|name| name.contains('/'));
    others.sort_unstable();
    names.extend(others);

    let periods = if repeats { [5 * YEAR, YEAR] } else { [YEAR, 1] };
    let sample = |first: DateTime, day: i32| {
        let local = first.checked_add(day.days()).ok()?;
        Some((local, offset(&local.to_string())?))
    };
    let sample_period = |first: DateTime, days: i32| {
        let mut offsets = vec![sample(first, 0)?];
        for day in (7..=days).step_by(7) {
            let next = sample(first, day)?;
            // The calculation of an offset is slow, so look at each day only near a change.
            if offsets.last().is_none_or(|(_, last)| *last != next.1) {
                for between in day - 6..day {
                    offsets.push(sample(first, between)?);
                }
            }
            offsets.push(next);
        }
        Some(offsets)
    };
    let find = |firsts: &[DateTime], is_permitted: &dyn Fn(&str) -> bool| {
        periods.into_iter().find_map(|days| {
            let offsets: Option<Vec<_>> = firsts.iter().map(|f| sample_period(*f, days)).collect();
            let offsets = offsets?.concat();
            let mut names = names.iter();
            names
                .find(|name| has_offsets(name, &offsets) && is_permitted(name))
                .cloned()
        })
    };
    find(&firsts, &|_| true).or_else(|| {
        if !repeats || start >= today {
            return None;
        }
        let weeks = (0..=5 * YEAR).step_by(7);
        let past: Vec<_> = weeks.map(|day| sample(start, day)).collect::<Option<_>>()?;
        find(&[today], &|name| {
            let different = past.iter().filter(|one| !has_offsets(name, &[**one]));
            different.count() * 8 <= past.len()
        })
    })
}

/// Returns true if zone `name` has each of the UTC offsets `offsets` at its local time.
fn has_offsets(name: &str, offsets: &[(DateTime, i64)]) -> bool {
    let Some(zone) = zone_of(name) else {
        return false;
    };
    offsets.iter().all(|(local, expected)| {
        let is_expected = |offset: jiff::tz::Offset| i64::from(offset.seconds()) == *expected;
        match zone.to_ambiguous_timestamp(*local).offset() {
            AmbiguousOffset::Unambiguous { offset } => is_expected(offset),
            // Both offsets are correct for a skipped or a repeated time.
            AmbiguousOffset::Gap { before, after } | AmbiguousOffset::Fold { before, after } => {
                is_expected(before) || is_expected(after)
            }
        }
    })
}
