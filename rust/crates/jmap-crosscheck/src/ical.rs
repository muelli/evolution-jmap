// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cross-checks our JSCalendar (RFC 8984) mapping against `ical-rs`.

use ical::{
    recur::{IcalRecurDateTime, set::IcalRecurSet},
    tree::cst::IcalCst,
};
use serde_json::Value;

/// Our mapping's JSCalendar output for an iCalendar text.
///
/// # Errors
///
/// Returns the mapping error when `ical_text` does not parse.
pub fn our_jscalendar(ical_text: &str) -> Result<Value, jmap_ical::ICalError> {
    let event = jmap_ical::ical_to_event(ical_text)?;
    Ok(serde_json::to_value(event).expect("a CalendarEvent always serializes"))
}

/// `ical-rs`'s JSCalendar output for the same iCalendar text as an RFC 8984 Group.
///
/// # Errors
///
/// Returns parse error when `ical_text` does not parse.
pub fn their_jscalendar(ical_text: &str) -> Result<Value, String> {
    let cst = IcalCst::parse(ical_text.as_bytes()).map_err(|err| format!("{err:?}"))?;
    let cal = cst.decode();
    Ok(cal.to_jscalendar())
}

/// `ical-rs`'s JSCalendar output for the same iCalendar text as JSCalendar 2.0.
///
/// # Errors
///
/// Returns parse error when `ical_text` does not parse.
pub fn their_jscalendar_v2(ical_text: &str) -> Result<Value, String> {
    let cst = IcalCst::parse(ical_text.as_bytes()).map_err(|err| format!("{err:?}"))?;
    let cal = cst.decode();
    Ok(cal.to_jscalendar_as(ical::jscalendar::IcalJscalendarVersion::V2_0))
}

/// Normalizes JSCalendar values by removing fields with default values
/// permitted to be omitted under RFC 8984 and jscalendarbis.
pub fn normalize_jscalendar(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut normalized = serde_json::Map::new();
            for (k, v) in map {
                // Drop empty collections
                if matches!(v, Value::Object(obj) if obj.is_empty())
                    || matches!(v, Value::Array(arr) if arr.is_empty())
                {
                    continue;
                }

                // RFC 8984 defaults
                if k == "privacy" && v == "public" {
                    continue;
                }
                if k == "freeBusyStatus" && v == "busy" {
                    continue;
                }
                if k == "priority" && v == 0 {
                    continue;
                }
                if k == "sequence" && v == 0 {
                    continue;
                }
                if k == "status" && v == "confirmed" {
                    continue;
                }

                normalized.insert(k.clone(), normalize_jscalendar(v));
            }
            Value::Object(normalized)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_jscalendar).collect()),
        _ => value.clone(),
    }
}

/// Expands recurrence instances from an iCalendar text for a given UID over one year.
///
/// # Errors
///
/// Returns parse error if `ical_text` cannot be parsed.
pub fn expand_recurrences(
    ical_text: &str,
    uid: &str,
    start_year: i32,
) -> Result<Vec<String>, String> {
    let cst = IcalCst::parse(ical_text.as_bytes()).map_err(|err| format!("{err:?}"))?;
    let cal = cst.decode();
    let set = IcalRecurSet::of_uid(&cal.components, uid);
    let mut instances = Vec::new();
    let window_start = IcalRecurDateTime::date(start_year, 1, 1);
    let window_end = IcalRecurDateTime::date(start_year + 1, 1, 1);

    for occurrence in set.expand() {
        let at = occurrence.start;
        if at < window_start {
            continue;
        }
        if at >= window_end {
            break;
        }
        instances.push(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            at.year, at.month, at.day, at.hour, at.minute, at.second
        ));
    }
    Ok(instances)
}
