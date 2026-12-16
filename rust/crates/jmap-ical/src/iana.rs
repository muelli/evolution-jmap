// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! UTC offsets of an IANA time zone, for an `UNTIL` in UTC (RFC 5545 §3.3.10).
//!
//! The data comes from the zoneinfo files of the system, as for libical.
//! The drawing side has only the name of the zone. The reading side uses this
//! data when the document has no `VTIMEZONE`.

use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, TimeZone};

/// Parses a LocalDateTime and ignores a fraction of a second.
fn civil(local: &str) -> Option<DateTime> {
    local.get(..19)?.parse().ok()
}

/// Returns the offset of zone `name` at the UTC instant `utc` (written without `Z`).
pub(crate) fn offset_at(name: &str, utc: &str) -> Option<i64> {
    let zone = TimeZone::get(name).ok()?;
    let instant = TimeZone::UTC.to_timestamp(civil(utc)?).ok()?;
    Some(i64::from(zone.to_offset(instant).seconds()))
}

/// Returns the offset that turns the local time `local` of zone `name` into UTC.
///
/// A repeated local time takes the smaller offset, which gives the later instant.
/// A skipped local time takes the offset before the gap (RFC 5545 §3.3.5).
pub(crate) fn offset_of_local(name: &str, local: &str) -> Option<i64> {
    let zone = TimeZone::get(name).ok()?;
    let offset = match zone.to_ambiguous_timestamp(civil(local)?).offset() {
        AmbiguousOffset::Unambiguous { offset } => offset,
        AmbiguousOffset::Gap { before, .. } => before,
        AmbiguousOffset::Fold { before, after } => before.min(after),
    };
    Some(i64::from(offset.seconds()))
}
