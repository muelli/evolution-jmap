// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cross-checks our JSCalendar (RFC 8984) mapping against `ical-rs`.

use ical::{
    jscalendar::IcalJscalendarVersion,
    recur::{IcalRecurDateTime, instant::IcalRecurTimeline},
    tree::cst::IcalCst,
    tzdb,
};
use serde_json::{Map, Value};
use std::{fs, path::PathBuf};

/// Every `.ics` fixture of `jmap-ical`, as (file name, text), sorted by name.
pub fn fixtures() -> Vec<(String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../jmap-ical/tests/fixtures");
    let mut found: Vec<(String, String)> = fs::read_dir(dir)
        .expect("the fixtures directory exists")
        .map(|entry| entry.expect("a readable directory entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("ics"))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = fs::read_to_string(&path).expect("a fixture file reads as UTF-8");
            (name, text)
        })
        .collect();
    found.sort();
    found
}

/// The mock's seeded calendar events (`seed_scale_account`, 25 events).
pub fn seed_events() -> Vec<jmap_proto::calendars::CalendarEvent> {
    let mut state = jmap_mock::ServerState::new();
    let account = state.add_account("A1", "alice@example.com");
    let options = jmap_mock::scale::ScaleSeedOptions {
        events: 25,
        mails: 0,
        mailboxes: 0,
        contacts: 0,
    };
    jmap_mock::scale::seed_scale_account(account, &options);
    account
        .calendar_events
        .iter()
        .map(|(_, event)| event.clone())
        .collect()
}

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
    Ok(cal.to_jscalendar_as(IcalJscalendarVersion::V2_0))
}

/// The series event of `ical-rs`'s JSCalendar 2.0 group: the first entry
/// without a `recurrenceId`.
///
/// # Errors
///
/// Returns parse error when `ical_text` does not parse or holds no event.
pub fn their_event(ical_text: &str) -> Result<Value, String> {
    let group = their_jscalendar_v2(ical_text)?;
    group
        .get("entries")
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("recurrenceId").is_none())
        })
        .cloned()
        .ok_or_else(|| "no series event in the group".to_owned())
}

/// Members left out of the comparison: envelope data, the `iCalendar`
/// escape hatch (RFC 8984 §5), and store-owned data we never read.
const SET_ASIDE: [&str; 9] = [
    "@type",
    "calendarIds",
    "iCalendar",
    "prodId",
    "method",
    "version",
    "created",
    "updated",
    "sequence",
];

/// Maps whose keys are the sender's own choice (RFC 8984 §1.4.4, `Id`).
const ARBITRARY_KEYS: [&str; 5] = [
    "alerts",
    "links",
    "locations",
    "participants",
    "virtualLocations",
];

/// Whether `value` is the default RFC 8984 gives member `key`, so a side may
/// leave it out.
fn is_default(key: &str, value: &Value) -> bool {
    match key {
        "privacy" => value == "public",
        "freeBusyStatus" => value == "busy",
        "priority" | "scheduleSequence" => value == 0,
        "status" => value == "confirmed",
        "showWithoutTime" | "excluded" | "expectReply" | "useDefaultAlerts" => value == false,
        "duration" => value == "PT0S",
        "interval" => value == 1,
        "rscale" => value == "gregorian",
        "skip" => value == "omit",
        "firstDayOfWeek" => value == "mo",
        "participationStatus" => value == "needs-action",
        "relativeTo" => value == "start",
        "action" => value == "display",
        _ => false,
    }
}

/// Normalizes a JSCalendar event for comparison.
///
/// Drops `SET_ASIDE` members, defaults and empty collections, turns
/// `ARBITRARY_KEYS` maps into sorted lists, reads our `id` as `uid` (our
/// `UID` carries the `id`), spells the bis role `required` as RFC 8984's `attendee`, and
/// applies each `recurrenceOverrides` patch to its series.
pub fn normalize_event(event: &Value) -> Value {
    let mut event = event.clone();
    if let Some(map) = event.as_object_mut()
        && let Some(id) = map.remove("id")
    {
        map.insert("uid".to_owned(), id);
    }
    let overrides = event
        .as_object_mut()
        .and_then(|map| map.remove("recurrenceOverrides"));
    let mut normalized = normalize_jscalendar(&event);
    if let Some(Value::Object(overrides)) = overrides {
        let mut base = event.clone();
        if let Some(map) = base.as_object_mut() {
            map.remove("recurrenceRule");
        }
        let instances: Map<String, Value> = overrides
            .iter()
            .map(|(id, patch)| (id.clone(), instance_of(&base, id, patch)))
            .collect();
        if let Some(map) = normalized.as_object_mut() {
            map.insert("recurrenceOverrides".to_owned(), Value::Object(instances));
        }
    }
    normalized
}

/// The normalized instance a `recurrenceOverrides` patch stands for; it
/// starts at its recurrence id unless the patch moves it (RFC 8984 §4.3.5).
fn instance_of(base: &Value, id: &str, patch: &Value) -> Value {
    if patch.get("excluded") == Some(&Value::Bool(true)) {
        return serde_json::json!({ "excluded": true });
    }
    let mut instance = base.clone();
    if let Some(map) = instance.as_object_mut() {
        map.insert("start".to_owned(), Value::String(id.to_owned()));
    }
    if let Some(patch) = patch.as_object() {
        for (pointer, value) in patch {
            apply_patch(&mut instance, pointer, value);
        }
    }
    normalize_jscalendar(&instance)
}

/// Applies one PatchObject member (RFC 8984 §1.4.9): a JSON pointer without
/// its leading `/`; null removes.
fn apply_patch(target: &mut Value, pointer: &str, value: &Value) {
    let tokens: Vec<String> = pointer
        .split('/')
        .map(|token| token.replace("~1", "/").replace("~0", "~"))
        .collect();
    let Some((last, parents)) = tokens.split_last() else {
        return;
    };
    let mut at = target;
    for token in parents {
        let Some(next) = at.as_object_mut().and_then(|map| map.get_mut(token)) else {
            return;
        };
        at = next;
    }
    let Some(map) = at.as_object_mut() else {
        return;
    };
    if value.is_null() {
        map.remove(last);
    } else {
        map.insert(last.clone(), value.clone());
    }
}

/// Normalizes JSCalendar values by removing `SET_ASIDE` members, defaults
/// and empty collections, recursively.
pub fn normalize_jscalendar(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut normalized = Map::new();
            for (key, member) in map {
                if SET_ASIDE.contains(&key.as_str()) || is_default(key, member) {
                    continue;
                }
                let member = match (key.as_str(), member) {
                    ("roles", Value::Object(roles)) => Value::Object(
                        roles
                            .iter()
                            .map(|(role, set)| {
                                let role = if role == "required" { "attendee" } else { role };
                                (role.to_owned(), set.clone())
                            })
                            .collect(),
                    ),
                    (key, Value::Object(entries)) if ARBITRARY_KEYS.contains(&key) => {
                        let mut list: Vec<Value> =
                            entries.values().map(normalize_jscalendar).collect();
                        list.sort_by_key(Value::to_string);
                        Value::Array(list)
                    }
                    _ => normalize_jscalendar(member),
                };
                if matches!(&member, Value::Object(obj) if obj.is_empty())
                    || matches!(&member, Value::Array(arr) if arr.is_empty())
                {
                    continue;
                }
                normalized.insert(key.clone(), member);
            }
            Value::Object(normalized)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_jscalendar).collect()),
        _ => value.clone(),
    }
}

/// One member where the two normalized events disagree.
#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    /// Slash-separated path of the member, from the event.
    pub path: String,
    pub ours: Option<Value>,
    pub theirs: Option<Value>,
}

impl Difference {
    /// The member name the difference is under, with a recurrence id left out:
    /// `recurrenceOverrides/2026-10-20T10:00:00/title` is `recurrenceOverrides/title`.
    pub fn member(&self) -> String {
        let mut parts = self.path.split('/');
        match parts.next() {
            Some("recurrenceOverrides") => {
                let _id = parts.next();
                match parts.next() {
                    Some(member) => format!("recurrenceOverrides/{member}"),
                    None => "recurrenceOverrides".to_owned(),
                }
            }
            Some(first) => first.to_owned(),
            None => String::new(),
        }
    }
}

/// Every member where two normalized events disagree.
pub fn differences(ours: &Value, theirs: &Value) -> Vec<Difference> {
    let mut found = Vec::new();
    compare("", ours, theirs, &mut found);
    found
}

fn compare(path: &str, ours: &Value, theirs: &Value, found: &mut Vec<Difference>) {
    if let (Value::Object(ours), Value::Object(theirs)) = (ours, theirs) {
        let mut keys: Vec<&String> = ours.keys().chain(theirs.keys()).collect();
        keys.sort();
        keys.dedup();
        for key in keys {
            let at = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}/{key}")
            };
            match (ours.get(key), theirs.get(key)) {
                (Some(our), Some(their)) => compare(&at, our, their, found),
                (our, their) => found.push(Difference {
                    path: at,
                    ours: our.cloned(),
                    theirs: their.cloned(),
                }),
            }
        }
    } else if ours != theirs {
        found.push(Difference {
            path: path.to_owned(),
            ours: Some(ours.clone()),
            theirs: Some(theirs.clone()),
        });
    }
}

/// Seconds since the epoch of a JSCalendar `LocalDateTime` or `UTCDateTime`,
/// read as if on UTC.
pub fn civil_seconds(value: &str) -> Option<i64> {
    let digit = |range: std::ops::Range<usize>| value.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (digit(0..4)?, digit(5..7)?, digit(8..10)?);
    let (hour, minute, second) = if value.len() >= 19 {
        (digit(11..13)?, digit(14..16)?, digit(17..19)?)
    } else {
        (0, 0, 0)
    };
    let date = IcalRecurDateTime::date(
        i32::try_from(year).ok()?,
        u8::try_from(month).ok()?,
        u8::try_from(day).ok()?,
    );
    Some(date.seconds() + hour * 3600 + minute * 60 + second)
}

/// The window a year of recurrences is compared over: from two days before
/// `start` (read as if on UTC, so any zone's first instance is inside) to 366
/// days after that.
pub fn year_window(start: &str) -> Option<(i64, i64)> {
    let from = civil_seconds(start)? - 2 * 86_400;
    Some((from, from + 366 * 86_400))
}

/// The instants, in seconds since the epoch, `ical-rs` places the series of
/// `uid` at within `[from, until)`: each instance's identity, so a moved
/// override counts where its series put it. Zones resolve through the
/// calendar's own `VTIMEZONE`s, then the IANA database.
///
/// # Errors
///
/// Returns parse error if `ical_text` cannot be parsed.
pub fn their_instants(
    ical_text: &str,
    uid: &str,
    from: i64,
    until: i64,
) -> Result<Vec<i64>, String> {
    let cst = IcalCst::parse(ical_text.as_bytes()).map_err(|err| format!("{err:?}"))?;
    let cal = cst.decode();
    let through = IcalRecurDateTime::from_seconds(until).year;
    let zones = tzdb::zones(&cal.components, through);
    let timeline = IcalRecurTimeline::of_uid(&cal.components, uid, &zones);
    Ok(timeline
        .expand(from, until)
        .map(|instant| instant.id_instant)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{civil_seconds, is_default, normalize_jscalendar};
    use serde_json::json;

    /// Each `is_default` key with its own RFC 8984 default value. A real
    /// server omits the member when its value is this one.
    #[test]
    fn is_default_holds_for_each_members_own_default_value() {
        let cases = [
            ("privacy", json!("public")),
            ("freeBusyStatus", json!("busy")),
            ("priority", json!(0)),
            ("scheduleSequence", json!(0)),
            ("status", json!("confirmed")),
            ("showWithoutTime", json!(false)),
            ("excluded", json!(false)),
            ("expectReply", json!(false)),
            ("useDefaultAlerts", json!(false)),
            ("duration", json!("PT0S")),
            ("interval", json!(1)),
            ("rscale", json!("gregorian")),
            ("skip", json!("omit")),
            ("firstDayOfWeek", json!("mo")),
            ("participationStatus", json!("needs-action")),
            ("relativeTo", json!("start")),
            ("action", json!("display")),
        ];
        for (key, value) in cases {
            assert!(
                is_default(key, &value),
                "{key} should be default at {value}"
            );
        }
    }

    /// A value a server would always send because it differs from the
    /// default: `is_default` must not drop it.
    #[test]
    fn is_default_does_not_hold_for_a_changed_value() {
        let cases = [
            ("freeBusyStatus", json!("free")),
            ("priority", json!(5)),
            ("scheduleSequence", json!(2)),
            ("status", json!("cancelled")),
            ("showWithoutTime", json!(true)),
            ("excluded", json!(true)),
            ("expectReply", json!(true)),
            ("useDefaultAlerts", json!(true)),
            ("duration", json!("PT1H")),
            ("rscale", json!("chinese")),
            ("skip", json!("forward")),
            ("firstDayOfWeek", json!("su")),
            ("participationStatus", json!("accepted")),
            ("relativeTo", json!("end")),
            ("action", json!("audio")),
        ];
        for (key, value) in cases {
            assert!(
                !is_default(key, &value),
                "{key} at {value} is not the RFC 8984 default"
            );
        }
    }

    /// A member whose value normalizes to an empty object is dropped
    /// entirely, not kept as `{}`.
    #[test]
    fn normalize_jscalendar_drops_a_member_that_normalizes_to_an_empty_object() {
        let value = json!({"keptProp": 1, "emptiedProp": {"status": "confirmed"}});
        assert_eq!(normalize_jscalendar(&value), json!({"keptProp": 1}));
    }

    /// A member that is already an empty array is dropped, the same as an
    /// empty object.
    #[test]
    fn normalize_jscalendar_drops_a_member_that_is_an_empty_array() {
        let value = json!({"keptProp": 1, "emptyList": []});
        assert_eq!(normalize_jscalendar(&value), json!({"keptProp": 1}));
    }

    /// A top-level array is recursed into, the same as an object: its own
    /// default and set-aside members are stripped from each entry.
    #[test]
    fn normalize_jscalendar_recurses_into_array_elements() {
        let value = json!([{"status": "confirmed", "keptProp": 1}]);
        assert_eq!(normalize_jscalendar(&value), json!([{"keptProp": 1}]));
    }

    /// A date-only `LocalDate` reads as midnight: no hour, minute or second
    /// term is added.
    #[test]
    fn civil_seconds_of_a_date_only_value_is_midnight() {
        let midnight = civil_seconds("2026-06-15T00:00:00").expect("a full midnight parses");
        let date_only = civil_seconds("2026-06-15").expect("a date-only value parses");
        assert_eq!(date_only, midnight);
    }

    /// The hour, minute and second terms of a full `LocalDateTime` are added
    /// with their own distinct weights, not confused with one another.
    #[test]
    fn civil_seconds_adds_hour_minute_and_second_at_their_own_weight() {
        let midnight = civil_seconds("2026-06-15T00:00:00").expect("a full midnight parses");
        let at = civil_seconds("2026-06-15T02:03:04").expect("a full datetime parses");
        assert_eq!(at - midnight, 2 * 3600 + 3 * 60 + 4);
    }
}
