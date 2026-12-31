// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user drags a whole series to another time of the day.
//!
//! Evolution then changes the start and the end of the event. It keeps the rule as it was.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use std::ffi::CString;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eds_sys::{E_CAL_OBJ_MOD_THIS, E_CAL_OBJ_MOD_THIS_AND_FUTURE, e_cache_sqlite_exec};
use glib_sys::GTRUE;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use offline_upload::Refuse;
use serde_json::{Value, json};

/// A server that takes each change. If the first value is true, the answer of an update gets lost.
/// If the second value is true, the server refuses each new event.
#[derive(Clone, Default)]
struct LostUpdates(Arc<AtomicBool>, Arc<AtomicBool>);

impl Refuse for LostUpdates {
    fn answer(&self, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        let is_create = String::from_utf8_lossy(body).contains(r#""create":{"#);
        (is_create && self.1.load(Ordering::SeqCst)).then(|| (500, Vec::new()))
    }

    fn loses_the_answer(&self, body: &[u8]) -> bool {
        self.0.load(Ordering::SeqCst) && String::from_utf8_lossy(body).contains(r#""update":{"#)
    }
}

type Fixture = offline_upload::Fixture<LostUpdates>;

const ZONES: [Option<&str>; 5] = [
    Some("Europe/Berlin"),
    Some("Pacific/Auckland"),
    Some("Etc/UTC"),
    Some("Etc/GMT-5"),
    None,
];

/// A daily series from 2026-12-28, 10:00, with `rule` and `overrides`.
fn with_series(zone: Option<&str>, rule: Value, overrides: Value) -> (Fixture, Id) {
    let fixture = Fixture::start();
    let start = "2026-12-28T10:00:00";
    let event = CalendarEvent::simple(fixture.calendar_id.clone(), "Daily", start, "PT1H");
    let mut event = serde_json::to_value(event).unwrap();
    event["uid"] = json!("daily-1");
    event["timeZone"] = json!(zone);
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "daily"});
    let members = rule.as_object().unwrap().clone();
    event["recurrenceRule"]
        .as_object_mut()
        .unwrap()
        .extend(members);
    if overrides != json!({}) {
        event["recurrenceOverrides"] = overrides;
    }
    let id = fixture.create(&serde_json::from_value(event).unwrap());
    fixture.upload_and_refresh();
    (fixture, id)
}

/// The event `title` on the server.
fn on_server(fixture: &Fixture, title: &str) -> Value {
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    let mut events = account.calendar_events.iter().map(|(_, event)| event);
    let event = events.find(|event| event.title.as_deref() == Some(title));
    serde_json::to_value(event.expect(title)).unwrap()
}

/// The row of the series.
fn row(fixture: &Fixture) -> String {
    let rows = fixture.backend.cached_components();
    let mut rows = rows.into_values();
    rows.find(|row| !row.contains("RECURRENCE-ID")).unwrap()
}

/// Drags the series from 10:00 to `hour`.
fn drag(fixture: &Fixture, hour: u32) {
    drag_from(fixture, 10, hour);
}

/// Drags the series to `hour`. Evolution keeps each other line.
fn drag_from(fixture: &Fixture, from: u32, hour: u32) {
    let (start, end) = (format!("T{from:02}0000"), format!("T{:02}0000", from + 1));
    let lines = row(fixture);
    let lines = lines.lines().map(|line| match line {
        _ if line.starts_with("DTSTART") => line.replace(&start, &format!("T{hour:02}0000")),
        _ if line.starts_with("DTEND") => line.replace(&end, &format!("T{:02}0000", hour + 1)),
        _ => line.to_owned(),
    });
    let edited = lines.collect::<Vec<_>>().join("\r\n") + "\r\n";
    fixture.modify_all(&edited).unwrap();
}

/// The event on the server after a drag to `hour`, online or offline.
fn dragged(fixture: &Fixture, hour: u32, is_online: bool) -> Value {
    fixture.set_online(is_online);
    drag(fixture, hour);
    fixture.set_online(true);
    let event = on_server(fixture, "Daily");
    let start = format!("2026-12-28T{hour:02}:00:00");
    assert_eq!(event["start"], json!(start), "{event}");
    event
}

/// Checks that the calendar has a row for each changed occurrence of `event`, and no other one.
fn assert_rows(fixture: &Fixture, ids: &[&str], name: &str) {
    let rows = fixture.backend.cached_components().into_values();
    let ids_of = |row: &String| {
        let line = row.lines().find(|line| line.starts_with("RECURRENCE-ID"));
        line.map(|line| {
            line.rsplit(':')
                .next()
                .unwrap()
                .trim_end_matches('Z')
                .to_owned()
        })
    };
    let mut found: Vec<String> = rows.filter_map(|row| ids_of(&row)).collect();
    found.sort();
    assert_eq!(found, ids, "{name}");
}

/// Each case is an end before the drag, the new hour, and the end after it.
#[test]
fn a_dragged_series_keeps_its_last_day() {
    let cases = [
        // Evolution writes such an end.
        ("2026-12-31T10:00:00", 14, "2026-12-31T14:00:00"),
        ("2026-12-31T10:00:00", 8, "2026-12-31T10:00:00"),
        ("2026-12-31T23:59:59", 14, "2026-12-31T23:59:59"),
        // A split of the series writes such an end.
        ("2026-12-31T09:59:59", 8, "2026-12-31T07:59:59"),
        ("2026-12-31T09:59:59", 0, "2026-12-30T23:59:59"),
        ("2026-12-31T09:59:59", 14, "2026-12-31T09:59:59"),
    ];
    for zone in ZONES {
        for (until, hour, wanted) in cases {
            for is_online in [true, false] {
                let name = format!("{zone:?} {until} {hour} online={is_online}");
                let (fixture, _) = with_series(zone, json!({ "until": until }), json!({}));
                let event = dragged(&fixture, hour, is_online);
                assert_eq!(event["recurrenceRule"]["until"], json!(wanted), "{name}");
            }
        }
    }
}

#[test]
fn a_dragged_series_keeps_its_deleted_and_changed_days() {
    let overrides = json!({
        "2026-12-28T10:00:00": {"title": "First"},
        "2026-12-29T10:00:00": {"excluded": true},
        "2026-12-30T10:00:00": {"title": "Own"},
        "2026-12-31T10:00:00": {"start": "2026-12-31T16:00:00"},
        // An additional day has its own time.
        "2027-01-20T10:00:00": {"title": "More"},
    });
    for zone in ZONES {
        for (hour, digits) in [(8, "T080000"), (14, "T140000")] {
            for is_online in [true, false] {
                let name = format!("{zone:?} {hour} online={is_online}");
                let (fixture, _) = with_series(zone, json!({"count": 5}), overrides.clone());
                let event = dragged(&fixture, hour, is_online);
                let at = |day: &str| format!("{day}T{hour:02}:00:00");
                let wanted = json!({
                    at("2026-12-28"): {"title": "First"},
                    at("2026-12-29"): {"excluded": true},
                    at("2026-12-30"): {"title": "Own"},
                    at("2026-12-31"): {"start": "2026-12-31T16:00:00"},
                    "2027-01-20T10:00:00": {"title": "More"},
                });
                assert_eq!(event["recurrenceOverrides"], wanted, "{name}");
                let days = ["20261228", "20261230", "20261231"].map(|day| format!("{day}{digits}"));
                let mut days: Vec<&str> = days.iter().map(String::as_str).collect();
                days.push("20270120T100000");
                if zone == Some("Etc/UTC") || zone == Some("Europe/Berlin") || zone.is_none() {
                    assert_rows(&fixture, &days, &name);
                }
                fixture.upload_and_refresh();
                assert_rows(&fixture, &days, &name);
                let series = row(&fixture);
                assert!(
                    series.contains(&format!("20261229{digits}")),
                    "{name}: {series}"
                );
                assert!(!series.contains("20261229T100000"), "{name}: {series}");
            }
        }
    }
}

/// The user drags the series offline. Another client deletes and changes days in the meantime.
#[test]
fn a_dragged_series_keeps_the_days_of_another_client() {
    let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), json!({}));
    fixture.set_online(false);
    drag(&fixture, 14);
    let days = json!({
        "2026-12-29T10:00:00": {"excluded": true},
        "2026-12-30T10:00:00": {"title": "Theirs"},
    });
    let patch = json!({ "recurrenceOverrides": days });
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.set_online(true);
    let wanted = json!({
        "2026-12-29T14:00:00": {"excluded": true},
        "2026-12-30T14:00:00": {"title": "Theirs"},
    });
    let event = on_server(&fixture, "Daily");
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// Offline, the calendar shows the deleted day again until the upload. The user deletes it again.
#[test]
fn a_day_that_the_user_deletes_after_the_drag_stays_deleted() {
    let gone = json!({"2026-12-29T10:00:00": {"excluded": true}});
    let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), gone);
    fixture.set_online(false);
    drag(&fixture, 14);
    for day in ["20261229T140000", "20261230T140000"] {
        fixture.remove_one(id.as_str(), Some(day));
    }
    fixture.set_online(true);
    let event = on_server(&fixture, "Daily");
    let wanted = json!({
        "2026-12-29T14:00:00": {"excluded": true},
        "2026-12-30T14:00:00": {"excluded": true},
    });
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// The user moves an occurrence and all later ones to another time.
#[test]
fn a_new_later_series_keeps_its_deleted_days_and_its_last_day() {
    let gone = json!({"2026-12-31T10:00:00": {"excluded": true}});
    for zone in ZONES {
        for (rule, hour, until) in [
            (json!({"count": 8}), 14, Value::Null),
            (
                json!({"until": "2027-01-04T10:00:00"}),
                14,
                json!("2027-01-04T14:00:00"),
            ),
            (
                json!({"until": "2027-01-04T10:00:00"}),
                8,
                json!("2027-01-04T10:00:00"),
            ),
        ] {
            for is_online in [true, false] {
                let name = format!("{zone:?} {rule} {hour} online={is_online}");
                let (fixture, _) = with_series(zone, rule.clone(), gone.clone());
                let shown = row(&fixture).replace("20261228", "20261230");
                let start = shown
                    .lines()
                    .find(|line| line.starts_with("DTSTART"))
                    .unwrap();
                let id = start.replacen("DTSTART", "RECURRENCE-ID", 1);
                let moved = start.replace("T100000", &format!("T{hour:02}0000"));
                let edited = shown
                    .replacen(start, &format!("{id}\r\n{moved}"), 1)
                    .replace("T110000", &format!("T{:02}0000", hour + 1))
                    .replacen("SUMMARY:Daily", "SUMMARY:Later", 1);
                fixture.set_online(is_online);
                let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
                fixture.save(&edited, scope).unwrap();
                fixture.set_online(true);
                let new = on_server(&fixture, "Later");
                assert_eq!(
                    new["start"],
                    json!(format!("2026-12-30T{hour:02}:00:00")),
                    "{name}"
                );
                assert_eq!(new["recurrenceRule"]["until"], until, "{name}: {new}");
                let id = format!("2026-12-31T{hour:02}:00:00");
                assert_eq!(
                    new["recurrenceOverrides"],
                    json!({id: {"excluded": true}}),
                    "{name}: {new}"
                );
            }
        }
    }
}

/// The occurrence on `day` in an editor, with a new title.
fn edited_day(fixture: &Fixture, day: &str) -> String {
    let shown = row(fixture).replace("20261228", day);
    let start = shown.lines().find(|line| line.starts_with("DTSTART"));
    let id = start.unwrap().replacen("DTSTART", "RECURRENCE-ID", 1);
    let lines = shown.lines().filter(|line| !line.starts_with("RRULE"));
    let text = lines.collect::<Vec<_>>().join("\r\n") + "\r\n";
    text.replacen("SUMMARY:Daily", &format!("{id}\r\nSUMMARY:Own"), 1)
}

/// Offline, the user drags the series two times, and deletes and changes days between the two.
#[test]
fn the_days_between_two_drags_follow_the_second_one() {
    let gone = json!({"2026-12-31T10:00:00": {"excluded": true}});
    for (hour, is_online) in [(16, true), (16, false), (10, true), (10, false)] {
        let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), gone.clone());
        fixture.set_online(is_online);
        drag(&fixture, 14);
        fixture.remove_one(id.as_str(), Some("20261229T140000"));
        let day = edited_day(&fixture, "20261230");
        let day = day.lines().filter(|line| !line.starts_with("EXDATE"));
        let day = day.collect::<Vec<_>>().join("\r\n") + "\r\n";
        fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        drag_from(&fixture, 14, hour);
        fixture.set_online(true);
        let event = on_server(&fixture, "Daily");
        let at = |day: &str| format!("{day}T{hour:02}:00:00");
        let wanted = json!({
            at("2026-12-29"): {"excluded": true},
            at("2026-12-30"): {"title": "Own"},
            at("2026-12-31"): {"excluded": true},
        });
        assert_eq!(
            event["recurrenceOverrides"], wanted,
            "{hour} online={is_online}"
        );
    }
}

/// An additional occurrence on a day of the series stays at its own time.
#[test]
fn an_added_occurrence_does_not_follow_the_series() {
    for (hour, is_online) in [(10, true), (10, false), (16, true), (16, false)] {
        let (fixture, _) = with_series(ZONES[0], json!({"count": 5}), json!(null));
        fixture.set_online(is_online);
        let shown = row(&fixture);
        let start = shown.lines().find(|line| line.starts_with("DTSTART"));
        let added = start.unwrap().replacen("DTSTART", "RDATE", 1);
        let added = added.replace("20261228T100000", "20261229T150000");
        let with_added = shown.replacen("RRULE", &format!("{added}\r\nRRULE"), 1);
        fixture.modify_all(&with_added).unwrap();
        let day = edited_day(&fixture, "20261229");
        let day = day.lines().filter(|line| !line.starts_with("RDATE"));
        let day = day.collect::<Vec<_>>().join("\r\n") + "\r\n";
        let day = day.replace("20261229T100000", "20261229T150000");
        let day = day.replace("20261229T110000", "20261229T160000");
        fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        if hour != 10 {
            drag(&fixture, hour);
        }
        fixture.set_online(true);
        let event = on_server(&fixture, "Daily");
        let days = event["recurrenceOverrides"].as_object().unwrap();
        let ids: Vec<_> = days.keys().collect();
        assert_eq!(ids, ["2026-12-29T15:00:00"], "{hour} online={is_online}");
        assert_eq!(days["2026-12-29T15:00:00"]["title"], "Own", "{days:?}");
    }
}

/// The user changes a day, deletes one and drags the series offline. The second upload finds the
/// series at its new time.
fn save_after_a_lost_answer(is_changed_again: bool) {
    let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), json!({}));
    fixture.set_online(false);
    let edited = edited_day(&fixture, "20261230");
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    fixture.remove_one(id.as_str(), Some("20261229T100000"));
    drag(&fixture, 14);
    fixture.refusal.0.store(true, Ordering::SeqCst);
    fixture.set_online(true);
    fixture.refusal.0.store(false, Ordering::SeqCst);
    if is_changed_again {
        fixture.set_online(false);
        let rows = fixture.backend.cached_components().into_values();
        let mut rows = rows.filter(|row| row.contains("RECURRENCE-ID"));
        let again = rows.next().unwrap();
        let again = again.replacen("SUMMARY:Own", "SUMMARY:Newer", 1);
        fixture.save(&again, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        fixture.set_online(true);
    }
    fixture.upload_and_refresh();
    let event = on_server(&fixture, "Daily");
    assert_eq!(event["start"], json!("2026-12-28T14:00:00"), "{event}");
    let title = if is_changed_again { "Newer" } else { "Own" };
    let wanted = json!({
        "2026-12-29T14:00:00": {"excluded": true},
        "2026-12-30T14:00:00": {"title": title},
    });
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

#[test]
fn a_changed_day_moves_one_time_if_the_answer_gets_lost() {
    save_after_a_lost_answer(false);
}

#[test]
fn a_newer_change_of_a_moved_day_stays_after_a_lost_answer() {
    save_after_a_lost_answer(true);
}

/// Another client moves the series. The user still sees the old time and changes two days.
#[test]
fn the_days_of_the_user_follow_a_series_that_another_client_moved() {
    let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), json!({}));
    fixture.set_online(false);
    let edited = edited_day(&fixture, "20261230");
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    fixture.remove_one(id.as_str(), Some("20261229T100000"));
    let account = fixture.server.account_id();
    let patch = json!({"start": "2026-12-28T14:00:00"});
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.set_online(true);
    let event = on_server(&fixture, "Daily");
    let wanted = json!({
        "2026-12-29T14:00:00": {"excluded": true},
        "2026-12-30T14:00:00": {"title": "Own"},
    });
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// The start line `name` of the series, in the zone or of the kind `kind`.
fn time_line(name: &str, kind: &str, day: &str, hour: u32) -> String {
    match kind {
        "" => format!("{name}:{day}T{hour:02}0000\r\n"),
        "Etc/UTC" => format!("{name}:{day}T{hour:02}0000Z\r\n"),
        "all day" => format!("{name};VALUE=DATE:{day}\r\n"),
        _ => format!("{name};TZID={kind}:{day}T{hour:02}0000\r\n"),
    }
}

/// Whether `line` is the end of the event. Evolution replaces a length with an end.
fn is_end(line: &str) -> bool {
    line.starts_with("DTEND") || line.starts_with("DURATION")
}

/// Moves the series to `hour` on `day` in the zone or of the kind `kind`. Evolution keeps each
/// other line.
fn move_to_kind(fixture: &Fixture, kind: &str, day: &str, hour: u32) {
    let shown = row(fixture);
    let edited: String = shown
        .lines()
        .map(|line| match line {
            _ if line.starts_with("DTSTART") => time_line("DTSTART", kind, day, hour),
            _ if is_end(line) && kind == "all day" => time_line("DTEND", kind, "20261229", 0),
            _ if is_end(line) => time_line("DTEND", kind, day, hour + 1),
            _ => format!("{line}\r\n"),
        })
        .collect();
    fixture.modify_all(&edited).unwrap();
}

/// Moves a series of `from` at 10:00 to `hour` in `to`, and checks its days and its end.
fn check_other_kind(from: &str, to: &str, hour: u32) {
    let overrides = json!({
        "2026-12-29T10:00:00": {"excluded": true},
        "2026-12-30T10:00:00": {"title": "Own"},
    });
    for (rule, is_online) in [(true, true), (true, false), (false, true), (false, false)] {
        let name = format!("{from:?} {to:?} {hour} until={rule} online={is_online}");
        let until = json!({"until": "2027-01-01T10:00:00"});
        let rule = if rule { until } else { json!({"count": 5}) };
        let zone = Some(from).filter(|zone| !zone.is_empty());
        let (fixture, _) = with_series(zone, rule, overrides.clone());
        fixture.set_online(is_online);
        move_to_kind(&fixture, to, "20261228", hour);
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let at = |day: &str| format!("{day}T{hour:02}:00:00");
        let wanted = json!({
            at("2026-12-29"): {"excluded": true},
            at("2026-12-30"): {"title": "Own"},
        });
        assert_eq!(event["start"], json!(at("2026-12-28")), "{name}: {event}");
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
        let until = event["recurrenceRule"]["until"].as_str();
        let last = at("2027-01-01");
        assert!(until.is_none_or(|until| until == last), "{name}: {event}");
        let day = match to {
            "all day" => "20261230".to_owned(),
            _ => format!("20261230T{hour:02}0000"),
        };
        assert_rows(&fixture, &[&day], &name);
    }
}

#[test]
fn a_series_in_another_time_zone_keeps_its_days() {
    for (to, hour) in [("America/New_York", 10), ("Pacific/Auckland", 10)] {
        check_other_kind("Europe/Berlin", to, hour);
    }
}

#[test]
fn a_series_at_the_same_instant_in_another_time_zone_keeps_its_days() {
    for (to, hour) in [("America/New_York", 4), ("Pacific/Auckland", 22)] {
        check_other_kind("Europe/Berlin", to, hour);
    }
}

#[test]
fn a_series_from_or_to_utc_keeps_its_days() {
    check_other_kind("Europe/Berlin", "Etc/UTC", 10);
    check_other_kind("Etc/UTC", "Europe/Berlin", 12);
}

#[test]
fn a_series_with_a_new_time_and_with_or_without_a_zone_keeps_its_days() {
    check_other_kind("Europe/Berlin", "", 14);
    check_other_kind("", "Europe/Berlin", 14);
}

#[test]
fn a_series_that_becomes_all_day_keeps_its_days() {
    check_other_kind("Europe/Berlin", "all day", 0);
    check_other_kind("", "all day", 0);
    // The day starts on another day in UTC.
    check_other_kind("Pacific/Auckland", "all day", 0);
}

/// The user changes an "all day" series to a series at 14:00.
#[test]
fn an_all_day_series_that_gets_a_time_keeps_its_days() {
    for (zone, is_online) in [
        ("Europe/Berlin", true),
        ("Europe/Berlin", false),
        ("", false),
    ] {
        let name = format!("{zone:?} online={is_online}");
        let fixture = Fixture::start();
        let start = "2026-12-28T00:00:00";
        let event = CalendarEvent::simple(fixture.calendar_id.clone(), "Daily", start, "P1D");
        let mut event = serde_json::to_value(event).unwrap();
        event["showWithoutTime"] = json!(true);
        event["timeZone"] = Value::Null;
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "daily", "until": "2027-01-01T00:00:00"});
        event["recurrenceOverrides"] = json!({
            "2026-12-29T00:00:00": {"excluded": true},
            "2026-12-30T00:00:00": {"title": "Own"},
        });
        fixture.create(&serde_json::from_value(event).unwrap());
        fixture.upload_and_refresh();
        fixture.set_online(is_online);
        move_to_kind(&fixture, zone, "20261228", 14);
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let wanted = json!({
            "2026-12-29T14:00:00": {"excluded": true},
            "2026-12-30T14:00:00": {"title": "Own"},
        });
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
        let until = &event["recurrenceRule"]["until"];
        assert_eq!(until, "2027-01-01T14:00:00", "{name}: {event}");
        assert_rows(&fixture, &["20261230T140000"], &name);
    }
}

/// The new zone has the same instant on the next day, or the user selects the next day.
#[test]
fn the_days_of_a_series_go_to_the_next_day_with_its_start() {
    for is_online in [true, false] {
        let overrides = json!({
            "2026-12-29T10:00:00": {"excluded": true},
            "2026-12-30T10:00:00": {"title": "Own"},
            "2026-12-31T10:00:00": {"start": "2026-12-31T16:00:00"},
            "2027-01-20T10:00:00": {"title": "More"},
        });
        let (fixture, _) =
            with_series(ZONES[0], json!({"until": "2027-01-01T10:00:00"}), overrides);
        fixture.set_online(is_online);
        move_to_kind(&fixture, "Pacific/Auckland", "20261229", 1);
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let days = event["recurrenceOverrides"].as_object().unwrap();
        assert_eq!(
            days["2026-12-30T01:00:00"],
            json!({"excluded": true}),
            "{event}"
        );
        assert_eq!(
            days["2026-12-31T01:00:00"],
            json!({"title": "Own"}),
            "{event}"
        );
        let own = json!({"start": "2026-12-31T16:00:00", "timeZone": "Europe/Berlin"});
        assert_eq!(days["2027-01-01T01:00:00"], own, "{event}");
        // An additional day stays at its instant.
        let more = &days["2027-01-20T22:00:00"];
        assert_eq!(more["title"], "More", "{event}");
        assert_eq!(days.len(), 4, "{event}");
        assert_eq!(
            event["recurrenceRule"]["until"], "2027-01-02T01:00:00",
            "{event}"
        );
    }
}

/// The user selects a new end in the same save. Evolution writes it at the new time.
#[test]
fn a_new_end_stays_in_another_time_zone() {
    let (fixture, _) = with_series(ZONES[0], json!({"until": "2027-01-01T10:00:00"}), json!({}));
    let shown = row(&fixture);
    let rule = shown
        .lines()
        .find(|line| line.starts_with("RRULE"))
        .unwrap();
    let start = shown
        .lines()
        .find(|line| line.starts_with("DTSTART"))
        .unwrap();
    let edited = shown
        .replacen(rule, "RRULE:FREQ=DAILY;UNTIL=20270104T210000Z", 1)
        .replacen(start, "DTSTART;TZID=Pacific/Auckland:20261228T100000", 1);
    fixture.modify_all(&edited).unwrap();
    let event = on_server(&fixture, "Daily");
    assert_eq!(
        event["recurrenceRule"]["until"], "2027-01-05T10:00:00",
        "{event}"
    );
}

/// The answer of the save gets lost, so the second upload finds the series in the new zone.
#[test]
fn a_series_in_another_time_zone_keeps_its_days_after_a_lost_answer() {
    let same_day = (
        "America/New_York",
        "20261228",
        10,
        [
            "2026-12-29T10:00:00",
            "2026-12-30T10:00:00",
            "2027-01-01T10:00:00",
        ],
    );
    let next_day = (
        "Pacific/Auckland",
        "20261229",
        1,
        [
            "2026-12-30T01:00:00",
            "2026-12-31T01:00:00",
            "2027-01-02T01:00:00",
        ],
    );
    for (is_changed_again, title, (zone, start, hour, [gone, own, last])) in [
        (false, "Own", same_day),
        (true, "Newer", same_day),
        (false, "Own", next_day),
        (true, "Newer", next_day),
    ] {
        let overrides = json!({
            "2026-12-29T10:00:00": {"excluded": true},
            "2026-12-30T10:00:00": {"title": "Own"},
        });
        let (fixture, _) =
            with_series(ZONES[0], json!({"until": "2027-01-01T10:00:00"}), overrides);
        fixture.set_online(false);
        move_to_kind(&fixture, zone, start, hour);
        fixture.refusal.0.store(true, Ordering::SeqCst);
        fixture.set_online(true);
        fixture.refusal.0.store(false, Ordering::SeqCst);
        if is_changed_again {
            fixture.set_online(false);
            let rows = fixture.backend.cached_components().into_values();
            let mut rows = rows.filter(|row| row.contains("RECURRENCE-ID"));
            let again = rows.next().unwrap();
            let again = again.replacen("SUMMARY:Own", "SUMMARY:Newer", 1);
            fixture.save(&again, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            fixture.set_online(true);
        }
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let wanted = json!({gone: {"excluded": true}, own: {"title": title}});
        assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
        assert_eq!(event["recurrenceRule"]["until"], last, "{event}");
    }
}

/// Another client deletes a day while the user selects another time zone offline.
#[test]
fn a_series_in_another_time_zone_keeps_the_days_of_another_client() {
    let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), json!({}));
    fixture.set_online(false);
    move_to_kind(&fixture, "America/New_York", "20261228", 14);
    let days = json!({
        "2026-12-29T10:00:00": {"excluded": true},
        "2026-12-30T10:00:00": {"title": "Theirs"},
    });
    let patch = json!({ "recurrenceOverrides": days });
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.set_online(true);
    let wanted = json!({
        "2026-12-29T14:00:00": {"excluded": true},
        "2026-12-30T14:00:00": {"title": "Theirs"},
    });
    let event = on_server(&fixture, "Daily");
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// The user selects another zone, or "all day", for an occurrence and all later ones.
#[test]
fn a_new_later_series_of_another_kind_keeps_its_days_and_its_last_day() {
    let gone = json!({"2026-12-31T10:00:00": {"excluded": true}});
    for (zone, kind, hour) in [
        (ZONES[0], "America/New_York", 10),
        (ZONES[0], "Pacific/Auckland", 10),
        (ZONES[0], "all day", 0),
        // The end is on another day in UTC.
        (ZONES[1], "all day", 0),
        (ZONES[2], "America/New_York", 10),
    ] {
        for is_online in [true, false] {
            let name = format!("{zone:?} {kind} online={is_online}");
            let until = json!({"until": "2027-01-04T10:00:00"});
            let (fixture, _) = with_series(zone, until, gone.clone());
            let shown = row(&fixture).replace("20261228", "20261230");
            let lines = shown.lines().map(|line| match line {
                _ if line.starts_with("DTSTART") => {
                    let id = line.replacen("DTSTART", "RECURRENCE-ID", 1);
                    format!("{id}\r\n{}", time_line("DTSTART", kind, "20261230", hour))
                }
                _ if is_end(line) && kind == "all day" => time_line("DTEND", kind, "20261231", 0),
                _ if is_end(line) => time_line("DTEND", kind, "20261230", hour + 1),
                _ => format!("{line}\r\n"),
            });
            let edited = lines.collect::<String>();
            let edited = edited.replacen("SUMMARY:Daily", "SUMMARY:Later", 1);
            fixture.set_online(is_online);
            fixture
                .save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
                .unwrap();
            fixture.set_online(true);
            let new = on_server(&fixture, "Later");
            let at = |day: &str| format!("{day}T{hour:02}:00:00");
            assert_eq!(new["start"], json!(at("2026-12-30")), "{name}: {new}");
            let until = &new["recurrenceRule"]["until"];
            assert_eq!(until, &json!(at("2027-01-04")), "{name}: {new}");
            let wanted = json!({at("2026-12-31"): {"excluded": true}});
            assert_eq!(new["recurrenceOverrides"], wanted, "{name}: {new}");
        }
    }
}

/// EDS writes a day that the user deletes offline in UTC.
#[test]
fn a_day_that_the_user_deletes_before_the_move_stays_deleted() {
    for (from, to, hour) in [
        ("Europe/Berlin", "America/New_York", 10),
        ("Europe/Berlin", "", 14),
        ("Europe/Berlin", "all day", 0),
        ("", "America/New_York", 10),
        ("", "all day", 0),
    ] {
        let zone = Some(from).filter(|zone| !zone.is_empty());
        let (fixture, id) = with_series(zone, json!({"count": 5}), json!({}));
        fixture.set_online(false);
        fixture.remove_one(id.as_str(), Some("20261229T100000"));
        move_to_kind(&fixture, to, "20261228", hour);
        fixture.set_online(true);
        let event = on_server(&fixture, "Daily");
        let day = format!("2026-12-29T{hour:02}:00:00");
        let wanted = json!({day: {"excluded": true}});
        assert_eq!(
            event["recurrenceOverrides"], wanted,
            "{from:?} {to:?}: {event}"
        );
    }
}

/// Evolution can write the end of the new series at its new time.
#[test]
fn a_new_later_series_keeps_an_end_that_the_editor_wrote() {
    for (kind, hour, end) in [
        ("Europe/Berlin", 8, "20270104T070000Z"),
        ("Europe/Berlin", 14, "20270104T130000Z"),
        ("America/New_York", 8, "20270104T130000Z"),
        ("Pacific/Auckland", 8, "20270103T190000Z"),
        ("Pacific/Auckland", 14, "20270104T010000Z"),
        ("all day", 0, "20270104"),
    ] {
        let until = json!({"until": "2027-01-04T10:00:00"});
        let (fixture, _) = with_series(ZONES[0], until, json!({}));
        let shown = row(&fixture).replace("20261228", "20261230");
        let lines = shown.lines().map(|line| match line {
            _ if line.starts_with("DTSTART") => {
                let id = line.replacen("DTSTART", "RECURRENCE-ID", 1);
                format!("{id}\r\n{}", time_line("DTSTART", kind, "20261230", hour))
            }
            _ if is_end(line) && kind == "all day" => time_line("DTEND", kind, "20261231", 0),
            _ if is_end(line) => time_line("DTEND", kind, "20261230", hour + 1),
            _ if line.starts_with("RRULE") => format!("RRULE:FREQ=DAILY;UNTIL={end}\r\n"),
            _ => format!("{line}\r\n"),
        });
        let edited = lines.collect::<String>();
        let edited = edited.replacen("SUMMARY:Daily", "SUMMARY:Later", 1);
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&edited, scope).unwrap();
        let new = on_server(&fixture, "Later");
        let last = format!("2027-01-04T{hour:02}:00:00");
        assert_eq!(
            new["recurrenceRule"]["until"],
            json!(last),
            "{kind} {hour}: {new}"
        );
    }
}

/// The answer gets lost, and the new zone has the same instant on the next day.
#[test]
fn a_series_moves_to_the_next_day_one_time_if_the_answer_gets_lost() {
    let gone = json!({"2026-12-29T10:00:00": {"excluded": true}});
    let until = json!({"until": "2027-01-01T10:00:00"});
    let (fixture, _) = with_series(ZONES[0], until, gone);
    fixture.set_online(false);
    move_to_kind(&fixture, "Pacific/Auckland", "20261229", 1);
    fixture.refusal.0.store(true, Ordering::SeqCst);
    fixture.set_online(true);
    fixture.refusal.0.store(false, Ordering::SeqCst);
    fixture.upload_and_refresh();
    let event = on_server(&fixture, "Daily");
    let wanted = json!({"2026-12-30T01:00:00": {"excluded": true}});
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
    let until = &event["recurrenceRule"]["until"];
    assert_eq!(until, "2027-01-02T01:00:00", "{event}");
}

/// Offline, the user moves the series, deletes and changes a day, and moves the series again.
#[test]
fn the_days_between_two_moves_to_other_zones_follow_the_second_one() {
    for (from, [(first, first_hour), (last, last_hour)]) in [
        (
            "Europe/Berlin",
            [("Asia/Tokyo", 20), ("America/New_York", 8)],
        ),
        // In Auckland, this is one day later than in Berlin.
        (
            "Europe/Berlin",
            [("Pacific/Auckland", 8), ("Europe/Berlin", 14)],
        ),
        ("Pacific/Auckland", [("Asia/Tokyo", 20), ("Asia/Tokyo", 10)]),
        (
            "Europe/Berlin",
            [("Europe/Berlin", 14), ("America/New_York", 10)],
        ),
        ("Europe/Berlin", [("", 10), ("Europe/Berlin", 20)]),
        ("", [("Asia/Tokyo", 8), ("", 14)]),
        // This is the same instant in UTC, one day later.
        ("Europe/Berlin", [("", 20), ("Pacific/Auckland", 9)]),
        ("America/New_York", [("all day", 0), ("Europe/Berlin", 8)]),
        ("Europe/Berlin", [("Asia/Tokyo", 14), ("all day", 0)]),
        ("Europe/Berlin", [("Etc/UTC", 14), ("America/New_York", 10)]),
    ] {
        for is_online in [true, false] {
            let name = format!("{from:?} {first:?} {last:?} {last_hour} online={is_online}");
            let zone = Some(from).filter(|zone| !zone.is_empty());
            let (fixture, id) = with_series(zone, json!({"count": 5}), json!({}));
            fixture.set_online(is_online);
            move_to_kind(&fixture, first, "20261228", first_hour);
            let day = match first {
                "all day" => "20261229".to_owned(),
                _ => format!("20261229T{first_hour:02}0000"),
            };
            fixture.remove_one(id.as_str(), Some(&day));
            let day = edited_day(&fixture, "20261230");
            let day = day.lines().filter(|line| !line.starts_with("EXDATE"));
            let day = day.map(|line| match line {
                _ if line.starts_with("DTEND;VALUE=DATE") => {
                    time_line("DTEND", first, "20261231", 0)
                }
                _ => format!("{line}\r\n"),
            });
            let day: String = day.collect();
            fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            move_to_kind(&fixture, last, "20261228", last_hour);
            fixture.set_online(true);
            let event = on_server(&fixture, "Daily");
            let at = |day: &str| format!("{day}T{last_hour:02}:00:00");
            let wanted = json!({
                at("2026-12-29"): {"excluded": true},
                at("2026-12-30"): {"title": "Own"},
            });
            assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
        }
    }
}

/// 10:00 in Tokyo is 20:00 in New York on the day before.
#[test]
fn a_day_after_the_move_is_not_the_day_with_the_same_instant() {
    for is_online in [true, false] {
        let (fixture, id) = with_series(Some("Asia/Tokyo"), json!({"count": 5}), json!({}));
        fixture.set_online(is_online);
        move_to_kind(&fixture, "America/New_York", "20261228", 20);
        fixture.remove_one(id.as_str(), Some("20261229T200000"));
        let day = edited_day(&fixture, "20261230");
        let day = day.lines().filter(|line| !line.starts_with("EXDATE"));
        let day: String = day.map(|line| format!("{line}\r\n")).collect();
        fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "Daily");
        let wanted = json!({
            "2026-12-29T20:00:00": {"excluded": true},
            "2026-12-30T20:00:00": {"title": "Own"},
        });
        assert_eq!(
            event["recurrenceOverrides"], wanted,
            "online={is_online}: {event}"
        );
    }
}

/// The user gives one day another time zone, but keeps its digits.
#[test]
fn a_day_with_its_own_zone_keeps_it_after_the_move() {
    for is_online in [true, false] {
        let (fixture, _) = with_series(ZONES[0], json!({"count": 5}), json!({}));
        fixture.set_online(is_online);
        move_to_kind(&fixture, "America/New_York", "20261228", 14);
        let day = edited_day(&fixture, "20261230");
        let day = day.lines().map(|line| match line {
            _ if line.starts_with("DTSTART") => time_line("DTSTART", "Asia/Tokyo", "20261230", 14),
            _ if is_end(line) => time_line("DTEND", "Asia/Tokyo", "20261230", 15),
            _ => format!("{line}\r\n"),
        });
        let day: String = day.collect();
        fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "Daily");
        let own = &event["recurrenceOverrides"]["2026-12-30T14:00:00"];
        assert_eq!(
            own["timeZone"],
            json!("Asia/Tokyo"),
            "online={is_online}: {event}"
        );
    }
}

/// The server can exclude a time that the rule does not give.
#[test]
fn an_excluded_time_that_is_no_day_of_the_series_deletes_no_day() {
    for (kind, hour) in [("Europe/Berlin", 14), ("America/New_York", 14)] {
        for is_online in [true, false] {
            let gone = json!({"2026-12-30T16:00:00": {"excluded": true}});
            let (fixture, _) = with_series(ZONES[0], json!({"count": 5}), gone);
            fixture.set_online(is_online);
            move_to_kind(&fixture, kind, "20261228", hour);
            fixture.set_online(true);
            let event = on_server(&fixture, "Daily");
            let days = &event["recurrenceOverrides"];
            assert!(
                days.get("2026-12-30T14:00:00").is_none(),
                "{kind} {is_online}: {event}"
            );
        }
    }
}

/// The user selects another day for the start in the same save. The other days keep their date.
#[test]
fn the_days_of_a_series_keep_their_date_if_the_user_selects_another_first_day() {
    let cases = [
        ("Europe/London", "20261227", 10),
        ("Europe/London", "20261229", 10),
        ("America/New_York", "20261229", 10),
        ("Pacific/Auckland", "20261227", 10),
    ];
    for (to, start, hour) in cases {
        for loses_answer in [false, true] {
            let name = format!("{to} {start} lost={loses_answer}");
            let overrides = json!({
                "2026-12-30T10:00:00": {"excluded": true},
                "2026-12-31T10:00:00": {"title": "Own"},
            });
            let until = json!({"until": "2027-01-02T10:00:00"});
            let (fixture, _) = with_series(ZONES[0], until, overrides);
            fixture.set_online(!loses_answer);
            move_to_kind(&fixture, to, start, hour);
            if loses_answer {
                fixture.refusal.0.store(true, Ordering::SeqCst);
                fixture.set_online(true);
                fixture.refusal.0.store(false, Ordering::SeqCst);
            }
            fixture.upload_and_refresh();
            let event = on_server(&fixture, "Daily");
            let wanted = json!({
                "2026-12-30T10:00:00": {"excluded": true},
                "2026-12-31T10:00:00": {"title": "Own"},
            });
            assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
            let until = &event["recurrenceRule"]["until"];
            assert_eq!(until, "2027-01-02T10:00:00", "{name}: {event}");
        }
    }
}

/// The new zone has the same instant on Tuesday. Evolution changes the day of the week in the rule
/// only if the user does it.
#[test]
fn the_days_of_a_weekly_series_follow_the_day_of_the_week_in_its_rule() {
    for (selects_tuesday, first, second) in [
        (false, "2027-01-04", "2027-01-11"),
        (true, "2027-01-05", "2027-01-12"),
    ] {
        let overrides = json!({
            "2027-01-04T10:00:00": {"excluded": true},
            "2027-01-11T10:00:00": {"title": "Own"},
        });
        let monday = json!([{"@type": "NDay", "day": "mo"}]);
        let rule = json!({"frequency": "weekly", "byDay": monday, "count": 6});
        let (fixture, _) = with_series(ZONES[0], rule, overrides);
        let edited: String = row(&fixture)
            .lines()
            .map(|line| match line {
                _ if line.starts_with("DTSTART") => {
                    time_line("DTSTART", "Pacific/Auckland", "20261229", 1)
                }
                _ if is_end(line) => time_line("DTEND", "Pacific/Auckland", "20261229", 2),
                _ if selects_tuesday => format!("{}\r\n", line.replace("BYDAY=MO", "BYDAY=TU")),
                _ => format!("{line}\r\n"),
            })
            .collect();
        fixture.modify_all(&edited).unwrap();
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let mut wanted = serde_json::Map::new();
        wanted.insert(format!("{first}T01:00:00"), json!({"excluded": true}));
        wanted.insert(format!("{second}T01:00:00"), json!({"title": "Own"}));
        assert_eq!(event["recurrenceOverrides"], json!(wanted), "{event}");
    }
}

/// The text of Evolution has the `RECURRENCE-ID` in UTC, its own name of the old zone in `EXDATE`,
/// and an end that is a date for "all day". The deleted day is after the change to summer time.
#[test]
fn a_new_later_series_of_evolution_keeps_its_deleted_days() {
    let gone = json!({
        "2026-12-31T10:00:00": {"excluded": true},
        "2027-04-05T10:00:00": {"excluded": true},
    });
    for (kind, hour) in [
        ("Europe/Berlin", 14),
        ("America/New_York", 10),
        ("Pacific/Auckland", 10),
        ("Etc/UTC", 10),
        ("all day", 0),
    ] {
        for is_online in [true, false] {
            let name = format!("{kind} online={is_online}");
            let until = json!({"until": "2027-04-10T10:00:00"});
            let (fixture, _) = with_series(ZONES[0], until, gone.clone());
            let shown = row(&fixture);
            let lines = shown.lines().map(|line| match line {
                _ if line.starts_with("DTSTART") => {
                    let start = time_line("DTSTART", kind, "20261230", hour);
                    format!("RECURRENCE-ID:20261230T090000Z\r\n{start}")
                }
                _ if is_end(line) && kind == "all day" => time_line("DTEND", kind, "20261231", 0),
                _ if is_end(line) => time_line("DTEND", kind, "20261230", hour + 1),
                _ if line.starts_with("RRULE") && kind == "all day" => {
                    "RRULE:FREQ=DAILY;UNTIL=20270410\r\n".to_owned()
                }
                _ if line.starts_with("EXDATE") => {
                    let zone = "TZID=/freeassociation.sourceforge.net/Europe/Berlin";
                    format!("{}\r\n", line.replacen("TZID=Europe/Berlin", zone, 1))
                }
                _ => format!("{line}\r\n"),
            });
            let edited = lines.collect::<String>();
            let edited = edited.replacen("SUMMARY:Daily", "SUMMARY:Later", 1);
            fixture.set_online(is_online);
            fixture
                .save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
                .unwrap();
            fixture.set_online(true);
            let new = on_server(&fixture, "Later");
            let at = |day: &str| format!("{day}T{hour:02}:00:00");
            assert_eq!(new["start"], json!(at("2026-12-30")), "{name}: {new}");
            let until = &new["recurrenceRule"]["until"];
            assert_eq!(until, &json!(at("2027-04-10")), "{name}: {new}");
            let wanted = json!({
                at("2026-12-31"): {"excluded": true},
                at("2027-04-05"): {"excluded": true},
            });
            assert_eq!(new["recurrenceOverrides"], wanted, "{name}: {new}");
        }
    }
}

/// The answer gets lost, and then another client changes the day that the user had changed before.
#[test]
fn a_day_of_another_client_stays_after_a_lost_answer_of_the_move() {
    for (zone, start, hour, day) in [
        ("America/New_York", "20261228", 10, "2026-12-30T10:00:00"),
        ("Pacific/Auckland", "20261229", 1, "2026-12-31T01:00:00"),
    ] {
        let own = json!({"2026-12-30T10:00:00": {"title": "Own"}});
        let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), own);
        fixture.set_online(false);
        move_to_kind(&fixture, zone, start, hour);
        fixture.refusal.0.store(true, Ordering::SeqCst);
        fixture.set_online(true);
        fixture.refusal.0.store(false, Ordering::SeqCst);
        fixture.set_online(false);
        let theirs = json!({day: {"title": "Theirs"}});
        let patch = json!({"recurrenceOverrides": theirs});
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        assert_eq!(event["recurrenceOverrides"], theirs, "{zone}: {event}");
    }
}

/// Offline, the second move makes the series start 24 hours later, so each day had the id of the
/// next one.
#[test]
fn a_deleted_day_does_not_get_lost_beside_a_changed_one_that_moves_too() {
    let (fixture, id) = with_series(Some("Asia/Tokyo"), json!({"count": 5}), json!({}));
    fixture.set_online(false);
    move_to_kind(&fixture, "Pacific/Auckland", "20261228", 8);
    fixture.remove_one(id.as_str(), Some("20261230T080000"));
    let day = edited_day(&fixture, "20261231");
    let day = day.lines().filter(|line| !line.starts_with("EXDATE"));
    let day: String = day.map(|line| format!("{line}\r\n")).collect();
    fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    move_to_kind(&fixture, "Europe/Berlin", "20261228", 20);
    fixture.set_online(true);
    let event = on_server(&fixture, "Daily");
    let wanted = json!({
        "2026-12-30T20:00:00": {"excluded": true},
        "2026-12-31T20:00:00": {"title": "Own"},
    });
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// Offline, the user changes or deletes a day, moves the series to another time zone, and then
/// changes or deletes the same day again.
#[test]
fn the_change_of_a_day_after_the_move_wins_over_the_one_before() {
    for deletes in [[true, false], [false, true], [false, false]] {
        let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), json!({}));
        fixture.set_online(false);
        let change = |title: &str, hour: u32, is_deletion: bool| {
            if is_deletion {
                fixture.remove_one(id.as_str(), Some(&format!("20261230T{hour}0000")));
                return;
            }
            let day = edited_day(&fixture, "20261230").replace("SUMMARY:Own", title);
            let day = day.lines().filter(|line| !line.starts_with("EXDATE"));
            let day: String = day.map(|line| format!("{line}\r\n")).collect();
            fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        };
        change("SUMMARY:Own", 10, deletes[0]);
        move_to_kind(&fixture, "America/New_York", "20261228", 14);
        change("SUMMARY:Newer", 14, deletes[1]);
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let newer = if deletes[1] {
            json!({"excluded": true})
        } else {
            json!({"title": "Newer"})
        };
        let wanted = json!({"2026-12-30T14:00:00": newer});
        assert_eq!(event["recurrenceOverrides"], wanted, "{deletes:?}: {event}");
    }
}

/// The row of the series `title`.
fn row_of(fixture: &Fixture, title: &str) -> String {
    let title = format!("SUMMARY:{title}\r\n");
    let rows = fixture.backend.cached_components().into_values();
    let mut series = rows.filter(|row| !row.contains("RECURRENCE-ID"));
    series.find(|row| row.contains(&title)).expect("a series")
}

/// The series `shown` in an editor, from `day` on at `hour` in the zone or of the kind `kind`.
fn from_day(shown: &str, kind: &str, day: &str, hour: u32) -> String {
    let next = format!("{}", day.parse::<u32>().unwrap() + 1);
    let lines = shown.lines().map(|line| match line {
        _ if line.starts_with("DTSTART") => time_line("DTSTART", kind, day, hour),
        _ if is_end(line) && kind == "all day" => time_line("DTEND", kind, &next, 0),
        _ if is_end(line) => time_line("DTEND", kind, day, hour + 1),
        _ => format!("{line}\r\n"),
    });
    lines.collect()
}

/// Changes the title of the occurrence on `day` at `hour` in the series `title`.
fn rename_day(fixture: &Fixture, title: &str, [kind, day]: [&str; 2], hour: u32) {
    let shown = from_day(&row_of(fixture, title), kind, day, hour);
    let names = ["RRULE", "EXDATE", "RDATE"];
    let is_rule = |line: &&str| names.iter().any(|name| line.starts_with(name));
    let lines = shown.lines().filter(|line| !is_rule(line));
    let text: String = lines.map(|line| format!("{line}\r\n")).collect();
    let id = time_line("RECURRENCE-ID", kind, day, hour);
    let title = format!("SUMMARY:{title}\r\n");
    let text = text.replacen(&title, &format!("{id}SUMMARY:Own\r\n"), 1);
    fixture.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
}

/// Moves the occurrence on `day` and all later ones to `new_hour` in the zone `to`.
fn move_later_days(fixture: &Fixture, [from, to]: [&str; 2], day: &str, hour: u32, new_hour: u32) {
    let id = time_line("RECURRENCE-ID", from, day, hour);
    let text = from_day(&row_of(fixture, "Daily"), to, day, new_hour);
    let text = text.replacen("SUMMARY:Daily\r\n", &format!("{id}SUMMARY:Later\r\n"), 1);
    let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    fixture.save(&text, scope).unwrap();
}

/// Offline, the user makes a new series with "This and Future", changes its days and moves it.
#[test]
fn the_days_of_a_series_that_no_server_has_follow_it() {
    for (from, to, hour) in [
        ("Europe/Berlin", "Europe/Berlin", 8),
        ("Europe/Berlin", "America/New_York", 14),
        ("Europe/Berlin", "all day", 0),
        // The old end is one day earlier in the new zone.
        ("Asia/Tokyo", "America/New_York", 20),
        ("", "Asia/Tokyo", 10),
        ("", "", 14),
    ] {
        let zone = Some(from).filter(|zone| !zone.is_empty());
        let until = json!({"until": "2027-01-04T10:00:00"});
        let (fixture, _) = with_series(zone, until, json!({}));
        fixture.set_online(false);
        move_later_days(&fixture, [from, from], "20261230", 10, 10);
        let shown = row_of(&fixture, "Later");
        let uid = shown.lines().find_map(|line| line.strip_prefix("UID:"));
        fixture.remove_one(uid.unwrap(), Some("20261231T100000"));
        rename_day(&fixture, "Later", [from, "20270102"], 10);
        let moved = from_day(&row_of(&fixture, "Later"), to, "20261230", hour);
        fixture.modify_all(&moved).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "Later");
        let at = |day: &str| format!("{day}T{hour:02}:00:00");
        let wanted = json!({
            at("2026-12-31"): {"excluded": true},
            at("2027-01-02"): {"title": "Own"},
        });
        let name = format!("{from:?} {to:?}: {event}");
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}");
        // An end after the last occurrence is still correct.
        let is_earlier = from == to && hour < 10;
        let last = at("2027-01-04").replace("T08", if is_earlier { "T10" } else { "T08" });
        assert_eq!(event["recurrenceRule"]["until"], json!(last), "{name}");
    }
}

/// Offline, the user changes and deletes days, moves the series, and then moves the later days.
#[test]
fn a_new_later_series_after_a_move_gets_the_deleted_days_and_no_changed_ones() {
    for (kind, hour) in [("Europe/Berlin", 14), ("Asia/Tokyo", 8), ("all day", 0)] {
        for is_changed_offline in [true, false] {
            let name = format!("{kind} {is_changed_offline}");
            let (fixture, id) = with_series(ZONES[0], json!({"count": 8}), json!({}));
            fixture.set_online(!is_changed_offline);
            fixture.remove_one(id.as_str(), Some("20270101T100000"));
            rename_day(&fixture, "Daily", ["Europe/Berlin", "20270102"], 10);
            fixture.set_online(false);
            move_to_kind(&fixture, kind, "20261228", hour);
            let day = time_line("", kind, "20270103", hour);
            let day = day.trim_end().rsplit(':').next();
            fixture.remove_one(id.as_str(), day);
            move_later_days(&fixture, [kind, "America/New_York"], "20261230", hour, 8);
            fixture.set_online(true);
            let old = on_server(&fixture, "Daily");
            assert_eq!(old.get("recurrenceOverrides"), None, "{name}: {old}");
            let new = on_server(&fixture, "Later");
            let wanted = json!({
                "2027-01-01T08:00:00": {"excluded": true},
                "2027-01-03T08:00:00": {"excluded": true},
            });
            assert_eq!(new["recurrenceOverrides"], wanted, "{name}: {new}");
        }
    }
}

/// Offline, the user deletes a day between two moves of the series, and then moves the later days.
#[test]
fn a_new_later_series_gets_a_day_deleted_between_two_moves() {
    let (fixture, id) = with_series(None, json!({}), json!({}));
    fixture.set_online(false);
    move_to_kind(&fixture, "Asia/Tokyo", "20261228", 8);
    fixture.remove_one(id.as_str(), Some("20270329T080000"));
    move_to_kind(&fixture, "Europe/Berlin", "20261228", 14);
    let zones = ["Europe/Berlin", "Europe/Berlin"];
    move_later_days(&fixture, zones, "20270101", 14, 16);
    fixture.set_online(true);
    let event = on_server(&fixture, "Later");
    let wanted = json!({"2027-03-29T16:00:00": {"excluded": true}});
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// The server refuses the new series and the move of it, so the changed day keeps its time.
#[test]
fn a_changed_day_stays_if_the_move_of_a_new_series_fails() {
    let (fixture, _) = with_series(None, json!({"count": 8}), json!({}));
    fixture.set_online(false);
    move_later_days(&fixture, ["", ""], "20261230", 10, 10);
    rename_day(&fixture, "Later", ["", "20270102"], 10);
    fixture.refusal.1.store(true, Ordering::SeqCst);
    fixture.set_online(true);
    let moved = from_day(&row_of(&fixture, "Later"), "", "20261230", 14);
    fixture.modify_all(&moved).unwrap_err();
    assert_rows(&fixture, &["20270102T100000"], "refused");
    fixture.set_online(false);
    fixture.modify_all(&moved).unwrap();
    assert_rows(&fixture, &["20270102T140000"], "offline");
    fixture.refusal.1.store(false, Ordering::SeqCst);
    fixture.set_online(true);
    let event = on_server(&fixture, "Later");
    let wanted = json!({"2027-01-02T14:00:00": {"title": "Own"}});
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// The disk is full when the user moves a new series offline. The save fails, and no day is lost.
#[test]
fn a_changed_day_stays_if_the_cache_cannot_store_its_new_time() {
    let fixture = with_new_series("Europe/Berlin");
    rename_day(&fixture, "Later", ["Europe/Berlin", "20270104"], 10);
    let run_sql = |statement: &str| {
        let statement = CString::new(statement).unwrap();
        let cache = fixture.backend.cache.cast();
        let none = ptr::null_mut();
        // SAFETY: a live cache and a NUL-terminated string.
        let done = unsafe { e_cache_sqlite_exec(cache, statement.as_ptr(), none, ptr::null_mut()) };
        assert_eq!(done, GTRUE, "{statement:?}");
    };
    // The cache stores the first of the two changed days, and not the second one.
    run_sql(
        "CREATE TRIGGER full BEFORE INSERT ON ECacheObjects \
         WHEN NEW.ECacheUID LIKE '%20270104T140000%' \
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    let before = fixture.backend.cached_components();
    let moved = from_day(&row_of(&fixture, "Later"), "Europe/Berlin", "20261230", 14);
    let failure = fixture.modify_all(&moved).unwrap_err();
    assert!(failure.contains("the disk is full"), "{failure}");
    assert_eq!(fixture.backend.cached_components(), before);

    run_sql("DROP TRIGGER full");
    fixture.modify_all(&moved).unwrap();
    fixture.set_online(true);
    let event = on_server(&fixture, "Later");
    let wanted = json!({
        "2026-12-31T14:00:00": {"excluded": true},
        "2027-01-02T14:00:00": {"title": "Own"},
        "2027-01-04T14:00:00": {"title": "Own"},
    });
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// An additional occurrence of a new series has its own time, also if the user changed it.
#[test]
fn a_changed_additional_occurrence_of_a_new_series_does_not_follow_it() {
    let berlin = "Europe/Berlin";
    let fixture = with_new_series(berlin);
    let later = row_of(&fixture, "Later");
    let more = "RDATE;TZID=Europe/Berlin:20270104T160000\r\nEND:VEVENT";
    let later = later.replacen("END:VEVENT", more, 1);
    fixture.modify_all(&later).unwrap();
    rename_day(&fixture, "Later", [berlin, "20270104"], 16);
    let moved = from_day(&row_of(&fixture, "Later"), berlin, "20261230", 14);
    fixture.modify_all(&moved).unwrap();
    let rows = ["20270102T140000", "20270104T160000"];
    assert_rows(&fixture, &rows, "after the move");
    fixture.set_online(true);
    let event = on_server(&fixture, "Later");
    let wanted = json!({
        "2026-12-31T14:00:00": {"excluded": true},
        "2027-01-02T14:00:00": {"title": "Own"},
        "2027-01-04T16:00:00": {"title": "Own"},
    });
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// An additional occurrence can name another time zone than its series, or have a length. It stays
/// at the same instant when a new series moves or goes to another zone.
#[test]
fn an_additional_occurrence_in_another_zone_stays_at_its_instant() {
    let (berlin, new_york) = ("Europe/Berlin", "America/New_York");
    let same_day = "RDATE;TZID=Europe/Berlin:20270104T160000";
    for (line, id, [kind, day, own], to, hour) in [
        (
            "RDATE;TZID=Asia/Tokyo:20270105T000000",
            16,
            [berlin, "20270104", "16"],
            berlin,
            14,
        ),
        (
            "RDATE:20270104T150000Z",
            16,
            ["Etc/UTC", "20270104", "15"],
            berlin,
            14,
        ),
        (
            "RDATE;VALUE=PERIOD;TZID=Europe/Berlin:20270104T160000/PT1H",
            10,
            [berlin, "20270104", "16"],
            new_york,
            8,
        ),
        (same_day, 15, [berlin, "20270104", "16"], "Etc/UTC", 9),
        // In the new zone, the day has the hour that the series had before.
        (same_day, 10, [berlin, "20270104", "16"], new_york, 8),
    ] {
        let name = format!("{line} {kind} {to}");
        let fixture = with_new_series(berlin);
        let later = row_of(&fixture, "Later");
        let later = later.replacen("END:VEVENT", &format!("{line}\r\nEND:VEVENT"), 1);
        fixture.modify_all(&later).unwrap();
        rename_day(&fixture, "Later", [kind, day], own.parse().unwrap());
        let moved = from_day(&row_of(&fixture, "Later"), to, "20261230", hour);
        fixture.modify_all(&moved).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "Later");
        let days = event["recurrenceOverrides"].as_object().unwrap();
        let ids: Vec<&String> = days.keys().collect();
        let regular = [
            format!("2026-12-31T{hour:02}:00:00"),
            format!("2027-01-02T{hour:02}:00:00"),
        ];
        let added = format!("2027-01-04T{id}:00:00");
        assert_eq!(ids, [&regular[0], &regular[1], &added], "{name}: {event}");
        assert_eq!(days[&added]["title"], json!("Own"), "{name}: {event}");
    }
}

/// The same for a series that the server has.
#[test]
fn an_additional_occurrence_at_the_old_hour_stays_in_a_new_zone() {
    let zones = ["Europe/Berlin", "America/New_York"];
    for (own, is_online) in [
        (json!({}), true),
        (json!({}), false),
        (json!({"title": "Own"}), true),
        (json!({"title": "Own"}), false),
    ] {
        let name = format!("{own} online={is_online}");
        let days = json!({"2026-12-30T16:00:00": own});
        let (fixture, _) = with_series(Some(zones[0]), json!({"count": 9}), days);
        fixture.set_online(is_online);
        let moved = from_day(&row(&fixture), zones[1], "20261228", 8);
        fixture.modify_all(&moved).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let days = event["recurrenceOverrides"].as_object().unwrap();
        let ids: Vec<&String> = days.keys().collect();
        assert_eq!(ids, ["2026-12-30T10:00:00"], "{name}: {event}");
    }
}

/// The start of a new series is on the next day in the new zone, so its days are too.
#[test]
fn the_days_of_a_new_series_go_to_the_next_day_with_its_start() {
    let berlin = "Europe/Berlin";
    let (fixture, _) = with_series(Some(berlin), json!({"count": 8}), json!({}));
    fixture.set_online(false);
    move_later_days(&fixture, [berlin, berlin], "20261230", 10, 10);
    rename_day(&fixture, "Later", [berlin, "20270102"], 10);
    let shown = row_of(&fixture, "Later");
    let uid = shown.lines().find_map(|line| line.strip_prefix("UID:"));
    fixture.remove_one(uid.unwrap(), Some("20270103T100000"));
    let shown = row_of(&fixture, "Later");
    let moved = from_day(&shown, "Pacific/Auckland", "20261231", 1);
    fixture.modify_all(&moved).unwrap();
    fixture.set_online(true);
    let event = on_server(&fixture, "Later");
    let wanted = json!({
        "2027-01-03T01:00:00": {"title": "Own"},
        "2027-01-04T01:00:00": {"excluded": true},
    });
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// An additional occurrence has its own time, so it does not go to the new series.
#[test]
fn an_additional_occurrence_stays_after_a_move_and_a_split() {
    let more = json!({"2026-12-31T16:00:00": {"title": "More"}});
    let (fixture, _) = with_series(None, json!({"count": 8}), more.clone());
    fixture.set_online(false);
    move_to_kind(&fixture, "", "20261228", 14);
    move_later_days(&fixture, ["", ""], "20261230", 14, 8);
    fixture.set_online(true);
    let event = on_server(&fixture, "Daily");
    assert_eq!(event["recurrenceOverrides"], more, "{event}");
}

/// Offline, the user moves the series, and then deletes a changed occurrence and all later ones.
#[test]
fn a_deletion_of_later_days_after_a_move_takes_a_changed_day_with_it() {
    let own = json!({"2026-12-30T10:00:00": {"title": "Own"}});
    let (fixture, id) = with_series(None, json!({"count": 8}), own);
    fixture.set_online(false);
    move_to_kind(&fixture, "", "20261228", 14);
    let scope = E_CAL_OBJ_MOD_THIS_AND_FUTURE;
    fixture.remove_scope(id.as_str(), Some("20261230T140000"), scope);
    fixture.set_online(true);
    let event = on_server(&fixture, "Daily");
    assert_eq!(event.get("recurrenceOverrides"), None, "{event}");
    assert_eq!(event["recurrenceRule"]["count"], json!(2), "{event}");
}

/// Offline, the user makes a new series from 2026-12-30, 10:00, and deletes and renames a day.
fn with_new_series(zone: &str) -> Fixture {
    let of_calendar = Some(zone).filter(|zone| !zone.is_empty());
    let (fixture, _) = with_series(of_calendar, json!({"count": 8}), json!({}));
    fixture.set_online(false);
    move_later_days(&fixture, [zone, zone], "20261230", 10, 10);
    let shown = row_of(&fixture, "Later");
    let uid = shown.lines().find_map(|line| line.strip_prefix("UID:"));
    fixture.remove_one(uid.unwrap(), Some("20261231T100000"));
    rename_day(&fixture, "Later", [zone, "20270102"], 10);
    fixture
}

/// "This and Future" from the first occurrence on changes the whole series.
#[test]
fn the_days_of_a_new_series_follow_a_move_from_its_first_occurrence_on() {
    let berlin = "Europe/Berlin";
    for (from, to, hour) in [
        (berlin, berlin, 14),
        (berlin, "Asia/Tokyo", 8),
        (berlin, "all day", 0),
        ("", "", 14),
    ] {
        let fixture = with_new_series(from);
        let text = from_day(&row_of(&fixture, "Later"), to, "20261230", hour);
        let id = time_line("RECURRENCE-ID", from, "20261230", 10);
        let text = text.replacen("SUMMARY:", &format!("{id}SUMMARY:"), 1);
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&text, scope).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "Later");
        let at = |day: &str| format!("{day}T{hour:02}:00:00");
        let wanted = json!({
            at("2026-12-31"): {"excluded": true},
            at("2027-01-02"): {"title": "Own"},
        });
        let name = format!("{from:?} {to:?}: {event}");
        assert_eq!(event["start"], json!(at("2026-12-30")), "{name}");
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}");
    }
}

/// The editor of a changed day is open while the user moves the new series, one or two times.
#[test]
fn an_editor_from_before_the_move_of_a_new_series_makes_no_second_day() {
    let berlin = "Europe/Berlin";
    // Evolution can write the id in UTC.
    let in_utc = "RECURRENCE-ID:20270102T090000Z";
    for (from, moves, id) in [
        (berlin, vec![(berlin, 14)], None),
        (berlin, vec![(berlin, 14)], Some(in_utc)),
        (
            berlin,
            vec![("Asia/Tokyo", 8), ("America/New_York", 10)],
            None,
        ),
        (berlin, vec![("America/New_York", 10)], Some(in_utc)),
        (berlin, vec![("all day", 0)], None),
        // After the move, the next day has the instant that this one had before.
        (
            "Asia/Tokyo",
            vec![("America/New_York", 20)],
            Some("RECURRENCE-ID:20270102T010000Z"),
        ),
        ("", vec![("", 14), ("", 8)], None),
    ] {
        let name = format!("{from:?} {moves:?} {id:?}");
        let fixture = with_new_series(from);
        let rows = fixture.backend.cached_components().into_values();
        let mut days = rows.filter(|row| row.contains("SUMMARY:Own\r\n"));
        let editor = days.next().unwrap().replace("SUMMARY:Own", "SUMMARY:Newer");
        let editor: String = editor
            .lines()
            .map(|line| match id {
                Some(id) if line.starts_with("RECURRENCE-ID") => format!("{id}\r\n"),
                _ => format!("{line}\r\n"),
            })
            .collect();
        let last = moves[moves.len() - 1].1;
        for (kind, hour) in moves {
            let moved = from_day(&row_of(&fixture, "Later"), kind, "20261230", hour);
            fixture.modify_all(&moved).unwrap();
        }
        fixture.save(&editor, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        let day = |day: &str| format!("{day}T{last:02}:00:00");
        fixture.set_online(true);
        let event = on_server(&fixture, "Later");
        let wanted = json!({
            day("2026-12-31"): {"excluded": true},
            day("2027-01-02"): {"title": "Newer"},
        });
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
    }
}

/// The text that the editor of Evolution saves for the series, with the start at `hour`.
///
/// The editor shows only the day of the end. It writes `end`, this day at the time of the start.
fn saved_in_editor(fixture: &Fixture, hour: u32, end: &str, title: &str) -> String {
    let lines = row(fixture);
    let lines = lines.lines().map(|line| match line {
        _ if line.starts_with("DTSTART") => line.replace("T100000", &format!("T{hour:02}0000")),
        _ if is_end(line) => line.replace("T110000", &format!("T{:02}0000", hour + 1)),
        _ if line.starts_with("RRULE") => format!("RRULE:FREQ=DAILY;UNTIL={end}"),
        _ => line.replace("SUMMARY:Daily", &format!("SUMMARY:{title}")),
    });
    lines.collect::<Vec<_>>().join("\r\n") + "\r\n"
}

/// The end is on 31 December before 10:00, so the last day is 30 December.
#[test]
fn a_new_title_adds_no_day_after_the_last_one() {
    for (zone, end) in [(ZONES[0], "20261231T090000Z"), (None, "20261231T100000")] {
        for until in ["2026-12-31T09:59:59", "2026-12-31T00:00:00"] {
            for is_online in [true, false] {
                let name = format!("{zone:?} {until} online={is_online}");
                let (fixture, _) = with_series(zone, json!({ "until": until }), json!({}));
                fixture.set_online(is_online);
                let edited = saved_in_editor(&fixture, 10, end, "New");
                fixture.modify_all(&edited).unwrap();
                fixture.set_online(true);
                let event = on_server(&fixture, "New");
                assert_eq!(event["recurrenceRule"]["until"], until, "{name}");
            }
        }
    }
}

#[test]
fn a_new_title_adds_no_day_that_the_user_deleted_with_all_later_ones() {
    for is_online in [true, false] {
        let (fixture, id) = with_series(ZONES[0], json!({}), json!({}));
        fixture.set_online(is_online);
        let from = Some("20261231T100000");
        fixture.remove_scope(id.as_str(), from, E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        let edited = saved_in_editor(&fixture, 10, "20261231T090000Z", "New");
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "New");
        let until = event["recurrenceRule"]["until"].as_str().unwrap();
        assert!(until < "2026-12-31T10:00:00", "online={is_online}: {until}");
    }
}

/// Each case is the new hour, the day and the hour of the end that the editor writes, and the end
/// on the server after it.
#[test]
fn a_save_with_a_new_time_or_end_has_the_last_day_that_the_user_saw() {
    for (hour, end, wanted) in [
        (8, "20261231T070000Z", "2026-12-30T08:00:00"),
        (14, "20261231T130000Z", "2026-12-31T09:59:59"),
        // The user selects a different end.
        (10, "20270102T090000Z", "2027-01-02T10:00:00"),
        (10, "20261230T090000Z", "2026-12-30T10:00:00"),
        (8, "20270102T070000Z", "2027-01-02T08:00:00"),
    ] {
        for is_online in [true, false] {
            let name = format!("{hour} {end} online={is_online}");
            let until = json!({"until": "2026-12-31T09:59:59"});
            let (fixture, _) = with_series(ZONES[0], until, json!({}));
            fixture.set_online(is_online);
            let edited = saved_in_editor(&fixture, hour, end, "New");
            fixture.modify_all(&edited).unwrap();
            fixture.set_online(true);
            let event = on_server(&fixture, "New");
            assert_eq!(event["recurrenceRule"]["until"], wanted, "{name}");
        }
    }
}

/// The new series also ends on 30 December.
#[test]
fn a_new_later_series_gets_no_day_after_the_last_one() {
    for is_online in [true, false] {
        let until = json!({"until": "2026-12-31T09:59:59"});
        let (fixture, _) = with_series(ZONES[0], until, json!({}));
        fixture.set_online(is_online);
        let edited = saved_in_editor(&fixture, 10, "20261231T090000Z", "Later");
        let edited = edited.replace("20261228T", "20261229T");
        let id = "BEGIN:VEVENT\r\nRECURRENCE-ID:20261229T090000Z\r\n";
        let edited = edited.replacen("BEGIN:VEVENT\r\n", id, 1);
        fixture
            .save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
            .unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "Later");
        let until = event["recurrenceRule"]["until"].as_str().unwrap();
        assert!(until < "2026-12-31T10:00:00", "online={is_online}: {until}");
    }
}

/// The user ends a series, and moves it before the server knows the end.
#[test]
fn a_series_that_ends_and_moves_offline_keeps_its_last_day() {
    for (from, to, hour) in [
        ("all day", "Europe/Berlin", 8),
        ("all day", "Pacific/Auckland", 8),
        ("Europe/Berlin", "Europe/Berlin", 8),
        ("Europe/Berlin", "America/New_York", 8),
        ("Europe/Berlin", "all day", 0),
    ] {
        let (fixture, id) = with_series(ZONES[0], json!({}), json!({}));
        if from == "all day" {
            move_to_kind(&fixture, from, "20261228", 0);
        }
        fixture.set_online(false);
        let day = match from {
            "all day" => "20261231",
            _ => "20261231T100000",
        };
        fixture.remove_scope(id.as_str(), Some(day), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        move_to_kind(&fixture, to, "20261228", hour);
        fixture.set_online(true);
        let event = on_server(&fixture, "Daily");
        let until = event["recurrenceRule"]["until"].as_str().unwrap();
        let days = ["2026-12-30", "2026-12-31"].map(|day| format!("{day}T{hour:02}:00:00"));
        assert!(
            days[0].as_str() <= until && until < days[1].as_str(),
            "{from} to {to}: {event}"
        );
    }
}

/// The new start is nearly at the same instant, on the day before. Each day of the series follows.
#[test]
fn a_series_that_ends_and_moves_offline_to_the_day_before_has_an_earlier_last_day() {
    let (fixture, id) = with_series(ZONES[1], json!({}), json!({}));
    fixture.set_online(false);
    let from = Some("20261231T100000");
    fixture.remove_scope(id.as_str(), from, E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    move_to_kind(&fixture, "Europe/Berlin", "20261227", 20);
    fixture.set_online(true);
    let event = on_server(&fixture, "Daily");
    assert_eq!(event["start"], "2026-12-27T20:00:00", "{event}");
    assert_eq!(
        event["recurrenceRule"]["until"], "2026-12-29T20:00:00",
        "{event}"
    );
}

/// How the editor of an occurrence names it. Evolution can write the id in UTC.
fn with_utc_id(text: &str, id: &str) -> String {
    let lines = text.lines().map(|line| match line {
        _ if line.starts_with("RECURRENCE-ID") => format!("RECURRENCE-ID:{id}\r\n"),
        _ => format!("{line}\r\n"),
    });
    lines.collect()
}

/// The editor of 2026-12-31, 10:00, is open while another client moves the series and changes a
/// title. `is_changed` is for a day that already had a change.
fn save_a_day_after_a_move(is_changed: bool, is_utc: bool, is_online: bool) {
    let berlin = "Europe/Berlin";
    let old_id = "2026-12-31T10:00:00";
    for (to, hour) in [
        (berlin, 14),
        ("Asia/Tokyo", 8),
        // The day has the same instant as before.
        ("Asia/Tokyo", 18),
        ("all day", 0),
        ("", 14),
    ] {
        let of_day = |title: &str| match is_changed {
            true => json!({"title": title}),
            false => json!({}),
        };
        let days = |id: &str, title: &str| match is_changed {
            true => json!({id: of_day(title)}),
            false => json!({}),
        };
        let (fixture, id) = with_series(Some(berlin), json!({"count": 8}), days(old_id, "Own"));
        let rows = fixture.backend.cached_components().into_values();
        let mut changed = rows.filter(|row| row.contains("RECURRENCE-ID"));
        let mut editor = changed.next().unwrap_or_else(|| {
            let shown = from_day(&row(&fixture), berlin, "20261231", 10);
            let lines = shown.lines().filter(|line| !line.starts_with("RRULE"));
            let shown: String = lines.map(|line| format!("{line}\r\n")).collect();
            let id = time_line("RECURRENCE-ID", berlin, "20261231", 10);
            shown.replacen("SUMMARY:", &format!("{id}SUMMARY:"), 1)
        });
        if is_utc {
            editor = with_utc_id(&editor, "20261231T090000Z");
        }

        let is_all_day = to == "all day";
        let at = |day: &str| format!("{day}T{hour:02}:00:00");
        let mut patch = json!({
            "start": at("2026-12-28"),
            "timeZone": Some(to).filter(|zone| !zone.is_empty() && !is_all_day),
            "recurrenceOverrides": days(&at("2026-12-31"), "Theirs"),
        });
        if is_all_day {
            patch["showWithoutTime"] = json!(true);
            patch["duration"] = json!("P1D");
        }
        if !is_changed {
            patch["title"] = json!("Theirs");
        }
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();

        fixture.set_online(is_online);
        let name = format!("{to:?} {hour}, {is_changed} {is_utc} {is_online}");
        let new_id = match is_all_day {
            true => "20261231".to_owned(),
            false => format!("20261231T{hour:02}0000"),
        };
        let edited = editor.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT");
        fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        assert_rows(&fixture, &[&new_id], &name);

        // The editor stays open, and shows the row.
        let rows = fixture.backend.cached_components().into_values();
        let mut shown = rows.filter(|row| row.contains("RECURRENCE-ID"));
        let shown = shown.next().unwrap().replace("\r\n ", "");
        let lines = shown.lines().map(|line| match line {
            _ if line.starts_with("LOCATION") => "LOCATION:Hall\r\n".to_owned(),
            _ => format!("{line}\r\n"),
        });
        let edited: String = lines.collect();
        fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        assert_rows(&fixture, &[&new_id], &name);

        fixture.set_online(true);
        fixture.upload_and_refresh();
        let state = fixture.server.state();
        let state = state.lock().unwrap();
        let events = &state.account(&account).unwrap().calendar_events;
        let event = serde_json::to_value(events.get(&id).unwrap()).unwrap();
        let mut days = event["recurrenceOverrides"].clone();
        let day = days.get_mut(at("2026-12-31")).expect(&name);
        let places = day.as_object_mut().unwrap().remove("locations");
        assert!(places.unwrap().to_string().contains("Hall"), "{name}");
        // The day keeps the title of the other client.
        let wanted = json!({at("2026-12-31"): of_day("Theirs")});
        assert_eq!(days, wanted, "{name}: {event}");
    }
}

#[test]
fn an_open_editor_of_a_day_follows_a_series_that_another_client_moved() {
    for is_utc in [false, true] {
        save_a_day_after_a_move(false, is_utc, true);
        save_a_day_after_a_move(true, is_utc, true);
    }
}

#[test]
fn an_open_editor_of_a_day_follows_a_moved_series_offline() {
    for is_utc in [false, true] {
        save_a_day_after_a_move(false, is_utc, false);
        save_a_day_after_a_move(true, is_utc, false);
    }
}

/// After the first save, the editor names the day by its new time in UTC. Before the move, that
/// was the time of the next day.
#[test]
fn a_second_save_after_a_move_changes_the_same_day() {
    let tokyo = "Asia/Tokyo";
    let (fixture, id) = with_series(Some(tokyo), json!({"count": 8}), json!({}));
    let shown = from_day(&row(&fixture), tokyo, "20261231", 10);
    let lines = shown.lines().filter(|line| !line.starts_with("RRULE"));
    let shown: String = lines.map(|line| format!("{line}\r\n")).collect();
    let line = time_line("RECURRENCE-ID", tokyo, "20261231", 10);
    let edited = shown.replacen("SUMMARY:Daily", &format!("{line}SUMMARY:Own"), 1);

    let patch = json!({"start": "2026-12-28T20:00:00", "timeZone": "America/New_York"});
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.upload_and_refresh();
    fixture.set_online(false);
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    assert_rows(&fixture, &["20261231T200000"], "first save");

    let rows = fixture.backend.cached_components().into_values();
    let mut shown = rows.filter(|row| row.contains("SUMMARY:Own\r\n"));
    let edited = shown
        .next()
        .unwrap()
        .replace("SUMMARY:Own", "SUMMARY:Newer");
    let edited = with_utc_id(&edited, "20270101T010000Z");
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    assert_rows(&fixture, &["20261231T200000"], "second save");

    fixture.set_online(true);
    let event = on_server(&fixture, "Daily");
    let wanted = json!({"2026-12-31T20:00:00": {"title": "Newer"}});
    assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
}

/// Evolution writes a time with no time zone with the same digits in UTC.
#[test]
fn an_open_editor_of_a_day_with_no_time_zone_follows_the_series() {
    for (is_online, to) in [(true, ""), (false, ""), (true, "Asia/Tokyo")] {
        let (fixture, id) = with_series(None, json!({"count": 8}), json!({}));
        let shown = from_day(&row(&fixture), "Etc/UTC", "20261231", 10);
        let lines = shown.lines().filter(|line| !line.starts_with("RRULE"));
        let shown: String = lines.map(|line| format!("{line}\r\n")).collect();
        let line = time_line("RECURRENCE-ID", "Etc/UTC", "20261231", 10);
        let edited = shown.replacen("SUMMARY:Daily", &format!("{line}SUMMARY:Own"), 1);

        let zone = Some(to).filter(|to| !to.is_empty());
        let patch = json!({"start": "2026-12-28T14:00:00", "timeZone": zone});
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();
        fixture.set_online(is_online);
        fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        assert_rows(&fixture, &["20261231T140000"], to);
        fixture.set_online(true);
        let event = on_server(&fixture, "Daily");
        let wanted = json!({"2026-12-31T14:00:00": {"title": "Own"}});
        assert_eq!(
            event["recurrenceOverrides"], wanted,
            "{is_online} {to:?}: {event}"
        );
    }
}

/// The editor of 2026-12-30 is open while another client moves the series and changes a title.
/// The event can define its own time zone, or have an additional occurrence on that day.
#[test]
fn an_open_editor_gives_no_old_title_back_after_a_move() {
    let (berlin, own) = ("Europe/Berlin", "/example.com/Office");
    let offset = json!({
        "@type": "TimeZoneRule",
        "start": "1970-01-01T00:00:00",
        "offsetFrom": "+0100",
        "offsetTo": "+0100",
    });
    let zones = json!({own: {"@type": "TimeZone", "tzId": own, "standard": [offset]}});
    for (from, to, hour, additional) in [
        (own, "all day", 0, None),
        (own, berlin, 14, None),
        (own, berlin, 10, None),
        ("all day", own, 14, None),
        (berlin, berlin, 14, Some("2026-12-30T06:00:00")),
        (berlin, "all day", 0, Some("2026-12-30T16:00:00")),
    ] {
        let of_kind = |kind: &str, hour: u32, title: &str, additional: Option<&str>| {
            let is_all_day = kind == "all day";
            let at = |day: u32| format!("2026-12-{day}T{hour:02}:00:00");
            let mut days = json!({at(30): {"title": title}});
            if let Some(id) = additional {
                days[id] = json!({"title": "Additional"});
            }
            json!({
                "start": at(28),
                "duration": if is_all_day { "P1D" } else { "PT1H" },
                "showWithoutTime": is_all_day,
                "timeZone": (!is_all_day).then_some(kind),
                "timeZones": (kind == own).then_some(&zones),
                "recurrenceOverrides": days,
            })
        };
        for is_online in [true, false] {
            let (fixture, id) = with_series(Some(berlin), json!({"count": 5}), json!({}));
            let account = fixture.server.account_id();
            let update = |patch| {
                let client = &fixture.client;
                client.event_update(&account, &id, patch).unwrap();
                fixture.upload_and_refresh();
            };
            let from_hour = if from == "all day" { 0 } else { 10 };
            update(of_kind(from, from_hour, "Old", additional));
            let rows = fixture.backend.cached_components().into_values();
            let mut rows = rows.filter(|row| row.contains("SUMMARY:Old\r\n"));
            let editor = rows.next().unwrap();
            let additional = additional.filter(|_| to != "all day");
            update(of_kind(to, hour, "New", additional));

            fixture.set_online(is_online);
            let edited = editor.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT");
            fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();
            let event = on_server(&fixture, "Daily");
            let mut days = event["recurrenceOverrides"].clone();
            let name = format!("{from:?} {to:?} {hour} {is_online}: {event}");
            let day = days.get_mut(format!("2026-12-30T{hour:02}:00:00"));
            let day = day.expect(&name).as_object_mut().unwrap();
            assert!(day.remove("locations").is_some(), "{name}");
            let wanted = of_kind(to, hour, "New", additional);
            assert_eq!(days, wanted["recurrenceOverrides"], "{name}");
        }
    }
}

/// The editor of a day is open while the user moves the new series, and during the upload.
/// `is_changed` is for a day that already had a change.
fn save_a_day_after_the_upload(is_changed: bool) {
    let (berlin, new_york) = ("Europe/Berlin", "America/New_York");
    for (from, to, hour, id_in_utc, is_online) in [
        (berlin, berlin, 14, None, true),
        ("", "", 14, None, false),
        (berlin, new_york, 10, Some("T090000Z"), false),
        // After the move, the next day has the instant that this one had before.
        ("Asia/Tokyo", new_york, 20, Some("T010000Z"), true),
    ] {
        let name = format!("{from:?} {to:?} {hour} {id_in_utc:?} {is_changed} {is_online}");
        let fixture = with_new_series(from);
        let day = if is_changed { "20270102" } else { "20270103" };
        let rows = fixture.backend.cached_components().into_values();
        let mut changed = rows.filter(|row| row.contains("SUMMARY:Own\r\n"));
        let mut editor = if is_changed {
            changed.next().unwrap()
        } else {
            let shown = from_day(&row_of(&fixture, "Later"), from, day, 10);
            let names = ["RRULE", "EXDATE", "RDATE"];
            let is_rule = |line: &&str| names.iter().any(|name| line.starts_with(name));
            let lines = shown.lines().filter(|line| !is_rule(line));
            let shown: String = lines.map(|line| format!("{line}\r\n")).collect();
            let id = time_line("RECURRENCE-ID", from, day, 10);
            shown.replacen("SUMMARY:Later", &format!("{id}SUMMARY:Own"), 1)
        };
        editor = editor.replace("SUMMARY:Own", "SUMMARY:Newer");
        if let Some(time) = id_in_utc {
            editor = with_utc_id(&editor, &format!("{day}{time}"));
        }

        let moved = from_day(&row_of(&fixture, "Later"), to, "20261230", hour);
        fixture.modify_all(&moved).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        fixture.set_online(is_online);
        fixture.save(&editor, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        fixture.set_online(true);

        let event = on_server(&fixture, "Later");
        let at = |day: &str| format!("{day}T{hour:02}:00:00");
        let mut wanted = json!({
            at("2026-12-31"): {"excluded": true},
            at("2027-01-02"): {"title": "Own"},
        });
        let day = if is_changed {
            "2027-01-02"
        } else {
            "2027-01-03"
        };
        wanted[at(day)] = json!({"title": "Newer"});
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
    }
}

#[test]
fn an_editor_of_a_changed_day_follows_a_new_series_that_moved_before_its_upload() {
    save_a_day_after_the_upload(true);
}

#[test]
fn an_editor_of_a_day_follows_a_new_series_that_moved_before_its_upload() {
    save_a_day_after_the_upload(false);
}

/// Another client moves the daily series `id` to `hour` in the zone or of the kind `kind`, with a
/// deleted and a renamed day.
fn move_by_another_client(fixture: &Fixture, id: &Id, kind: &str, hour: u32) {
    let is_all_day = kind == "all day";
    let at = |day: &str| format!("{day}T{hour:02}:00:00");
    let patch = json!({
        "start": at("2026-12-28"),
        "timeZone": Some(kind).filter(|kind| !kind.is_empty() && !is_all_day),
        "showWithoutTime": is_all_day,
        "duration": if is_all_day { "P1D" } else { "PT1H" },
        "recurrenceOverrides": {
            at("2026-12-30"): {"excluded": true},
            at("2027-01-01"): {"title": "Own"},
        },
    });
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, id, patch).unwrap();
}

/// The editor of the series is open while it moves. The user then adds only a place.
fn save_a_series_after_a_move(is_other: bool, has_days: bool, is_online: bool) {
    let berlin = "Europe/Berlin";
    let tokyo = "Asia/Tokyo";
    for (to, hour) in [
        (berlin, 14),
        (tokyo, 8),
        (tokyo, 10),
        ("all day", 0),
        ("", 14),
    ] {
        let (fixture, id) = with_series(Some(berlin), json!({"count": 9}), json!({}));
        let change_days = || {
            let uid = row(&fixture);
            let uid = uid.lines().find_map(|line| line.strip_prefix("UID:"));
            let day = Some("20261230T100000");
            let removed = fixture.try_remove_scope(uid.unwrap(), day, E_CAL_OBJ_MOD_THIS);
            removed.unwrap();
            rename_day(&fixture, "Daily", [berlin, "20270101"], 10);
            fixture.upload_and_refresh();
        };
        if has_days {
            change_days();
        }
        let editor = row(&fixture);
        if !has_days {
            change_days();
        }
        if is_other {
            move_by_another_client(&fixture, &id, to, hour);
        } else {
            let moved = from_day(&row(&fixture), to, "20261228", hour);
            fixture.modify_all(&moved).unwrap();
        }
        fixture.upload_and_refresh();
        let mut wanted = on_server(&fixture, "Daily");

        fixture.set_online(is_online);
        let edited = editor.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT");
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let mut event = on_server(&fixture, "Daily");
        let name = format!("{to:?}, {is_other} {has_days} {is_online}");
        let place = event["locations"].take().to_string();
        assert!(place.contains("Room"), "{name}: {place}");
        for event in [&mut wanted, &mut event] {
            let event = event.as_object_mut().unwrap();
            event.retain(|name, _| {
                ["start", "timeZone", "showWithoutTime", "duration"].contains(&name.as_str())
                    || name.starts_with("recurrence")
            });
        }
        assert_eq!(event, wanted, "{name}");
        let days = wanted["recurrenceOverrides"].as_object().unwrap();
        assert_eq!(days.len(), 2, "{name}: {wanted}");
    }
}

#[test]
fn an_open_editor_of_a_series_keeps_its_days_after_a_move() {
    for is_other in [false, true] {
        save_a_series_after_a_move(is_other, true, true);
        save_a_series_after_a_move(is_other, false, true);
    }
}

#[test]
fn an_open_editor_of_a_series_keeps_its_days_after_a_move_offline() {
    for is_other in [false, true] {
        save_a_series_after_a_move(is_other, true, false);
        save_a_series_after_a_move(is_other, false, false);
    }
}

/// The user selects a new time in an editor that was open during a move. This time is the newest.
#[test]
fn a_new_time_in_an_open_editor_of_a_moved_series_moves_its_days() {
    let berlin = "Europe/Berlin";
    for to in [berlin, "Asia/Tokyo"] {
        let days = json!({
            "2026-12-30T10:00:00": {"excluded": true},
            "2027-01-01T10:00:00": {"title": "Own"},
        });
        let (fixture, id) = with_series(Some(berlin), json!({"count": 9}), days);
        let editor = row(&fixture);
        move_by_another_client(&fixture, &id, to, 14);
        fixture.upload_and_refresh();
        fixture
            .modify_all(&from_day(&editor, berlin, "20261228", 20))
            .unwrap();
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        assert_eq!(
            event["start"],
            json!("2026-12-28T20:00:00"),
            "{to}: {event}"
        );
        assert_eq!(event["timeZone"], json!(berlin), "{to}: {event}");
        let wanted = json!({
            "2026-12-30T20:00:00": {"excluded": true},
            "2027-01-01T20:00:00": {"title": "Own"},
        });
        assert_eq!(event["recurrenceOverrides"], wanted, "{to}: {event}");
    }
}

/// The editor writes the end of a series at the time of the start, also if the user keeps it.
#[test]
fn an_open_editor_of_a_moved_series_keeps_its_end() {
    let berlin = "Europe/Berlin";
    // The other client can also leave the end as it was.
    for end in ["2027-01-01T14:00:00", "2027-01-02T09:59:59"] {
        let rule = json!({"until": "2027-01-02T09:59:59"});
        let (fixture, id) = with_series(Some(berlin), rule, json!({}));
        let editor = row(&fixture);
        let account = fixture.server.account_id();
        let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "until": end});
        let patch = json!({"start": "2026-12-28T14:00:00", "recurrenceRule": rule});
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();
        let lines = editor.lines().map(|line| match line {
            _ if line.starts_with("RRULE") => {
                "RRULE:FREQ=DAILY;UNTIL=20270102T090000Z\r\n".to_owned()
            }
            _ => format!("{line}\r\n"),
        });
        let edited: String = lines.collect();
        let edited = edited.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT");
        fixture.modify_all(&edited).unwrap();
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        assert_eq!(event["recurrenceRule"], rule, "{event}");
        assert_eq!(event["start"], json!("2026-12-28T14:00:00"), "{event}");
    }
}

/// Another client moves the series and gives it a later end. The user then selects a new time in
/// the open editor, and also a new end if `end` is not the one that the editor shows.
#[test]
fn a_new_time_and_end_in_an_open_editor_of_a_moved_series_keep_its_days() {
    let zone = ZONES[0];
    for (hour, end, wanted_end) in [
        (8, "20261231", "2027-01-05"),
        (8, "20270102", "2027-01-02"),
        // Only the end is new.
        (10, "20270102", "2027-01-02"),
    ] {
        for (has_deleted_day, is_online) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let days = |hour: u32| {
                let at = |day: &str| format!("{day}T{hour:02}:00:00");
                let mut days = json!({at("2026-12-29"): {"title": "Two"}});
                if has_deleted_day {
                    days[at("2026-12-30")] = json!({"excluded": true});
                }
                days
            };
            let rule = json!({"until": "2026-12-31T10:00:00"});
            let (fixture, id) = with_series(zone, rule, days(10));
            let edited = saved_in_editor(
                &fixture,
                hour,
                &format!("{end}T{:02}0000Z", hour - 1),
                "New",
            );
            let patch = json!({
                "start": "2026-12-28T14:00:00",
                "recurrenceRule/until": "2027-01-05T14:00:00",
                "recurrenceOverrides": days(14),
            });
            let account = fixture.server.account_id();
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();

            fixture.set_online(is_online);
            fixture.modify_all(&edited).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();
            let event = on_server(&fixture, "New");
            let new_hour = if hour == 8 { 8 } else { 14 };
            let name = format!("{hour} {end} {has_deleted_day} {is_online}: {event}");
            let start = format!("2026-12-28T{new_hour:02}:00:00");
            assert_eq!(event["start"], json!(start), "{name}");
            let until = event["recurrenceRule"]["until"].as_str().unwrap();
            let (last, time) = until.split_once('T').unwrap();
            assert_eq!(last, wanted_end, "{name}");
            assert!(time >= &start[11..], "{name}");
            assert_eq!(event["recurrenceOverrides"], days(new_hour), "{name}");
        }
    }
}

/// Another client changes only the time zone. The user then selects a new end in the open editor.
#[test]
fn a_new_end_in_an_open_editor_keeps_its_day_in_a_new_time_zone() {
    for (end, wanted) in [("20261229", "2026-12-30"), ("20270101", "2027-01-02")] {
        for is_online in [true, false] {
            let rule = json!({"until": "2026-12-31T10:00:00"});
            let (fixture, id) = with_series(Some("Pacific/Auckland"), rule, json!({}));
            let edited = saved_in_editor(&fixture, 10, &format!("{end}T210000Z"), "New");
            let account = fixture.server.account_id();
            let patch = json!({"timeZone": "Asia/Tokyo"});
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
            fixture.set_online(is_online);
            fixture.modify_all(&edited).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();
            let event = on_server(&fixture, "New");
            let until = event["recurrenceRule"]["until"].as_str().unwrap();
            assert_eq!(until, format!("{wanted}T10:00:00"), "{is_online}: {event}");
            assert_eq!(event["timeZone"], json!("Asia/Tokyo"), "{event}");
        }
    }
}

/// Another client moves the series, and then the user moves it offline. The editor of the user is
/// open since before both moves, and adds a place.
#[test]
fn an_open_editor_of_a_series_keeps_an_offline_move_after_another_one() {
    let berlin = "Europe/Berlin";
    for (to, hour) in [(berlin, 14), ("Asia/Tokyo", 14), ("Asia/Tokyo", 10)] {
        let days = json!({
            "2026-12-30T10:00:00": {"excluded": true},
            "2027-01-01T10:00:00": {"title": "Own"},
        });
        let (fixture, id) = with_series(Some(berlin), json!({"count": 9}), days);
        let editor = row(&fixture);
        move_by_another_client(&fixture, &id, to, hour);
        fixture.upload_and_refresh();

        fixture.set_online(false);
        let moved = from_day(&row(&fixture), to, "20261228", 16);
        fixture.modify_all(&moved).unwrap();
        let edited = editor.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT");
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        assert!(
            event["locations"].to_string().contains("Room"),
            "{to} {hour}"
        );
        assert_eq!(
            event["start"],
            json!("2026-12-28T16:00:00"),
            "{to} {hour}: {event}"
        );
        assert_eq!(event["timeZone"], json!(to), "{to} {hour}: {event}");
        let days = event["recurrenceOverrides"].as_object().unwrap();
        let ids: Vec<_> = days.keys().collect();
        let wanted = ["2026-12-30T16:00:00", "2027-01-01T16:00:00"];
        assert_eq!(ids, wanted, "{to} {hour}: {event}");
    }
}

/// The last day after a save in an editor that is older than `patch`, the change of another client.
///
/// The end before the change is `until`. The user moves the series to `hour` and gives it `end`.
fn last_day_after_a_save(
    until: &str,
    patch: Value,
    [hour, end]: [&str; 2],
    is_online: bool,
) -> String {
    let (fixture, id) = with_series(ZONES[0], json!({ "until": until }), json!({}));
    let edited = saved_in_editor(&fixture, hour.parse().unwrap(), end, "New");
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.upload_and_refresh();
    fixture.set_online(is_online);
    fixture.modify_all(&edited).unwrap();
    fixture.set_online(true);
    fixture.upload_and_refresh();
    let event: CalendarEvent = serde_json::from_value(on_server(&fixture, "New")).unwrap();
    let time = event.start.as_deref().unwrap()[10..].to_owned();
    let days = [
        "2026-12-30",
        "2026-12-31",
        "2027-01-01",
        "2027-01-02",
        "2027-01-05",
        "2027-01-06",
    ];
    let of_rule = jmap_ical::event::RuleOccurrences::of(&event);
    let last = days
        .iter()
        .rfind(|day| of_rule.contains(&format!("{day}{time}")));
    last.unwrap_or(&"none").to_string()
}

/// The editor always writes the end again, on the day that it shows and at the time of the start.
#[test]
fn an_open_editor_changes_no_end_that_the_user_did_not_change() {
    let (before, at_start) = ("2026-12-31T09:59:59", "2026-12-31T10:00:00");
    let moved =
        |until: &str| json!({"start": "2026-12-28T14:00:00", "recurrenceRule/until": until});
    let later = json!({"recurrenceRule/until": "2027-01-05T10:00:00"});
    for (until, patch, save, wanted) in [
        (
            before,
            moved("2026-12-31T13:59:59"),
            ["10", "20261231T090000Z"],
            "2026-12-30",
        ),
        (
            before,
            moved("2026-12-31T13:59:59"),
            ["08", "20261231T070000Z"],
            "2026-12-30",
        ),
        (
            at_start,
            moved("2026-12-31T14:00:00"),
            ["08", "20261231T070000Z"],
            "2026-12-31",
        ),
        (
            before,
            later.clone(),
            ["10", "20261231T090000Z"],
            "2027-01-05",
        ),
        (
            before,
            later.clone(),
            ["08", "20261231T070000Z"],
            "2027-01-05",
        ),
        (at_start, later, ["08", "20261231T070000Z"], "2027-01-05"),
        (
            at_start,
            json!({"start": "2026-12-28T14:00:00", "recurrenceRule/until": "2027-01-05T14:00:00"}),
            ["08", "20261231T070000Z"],
            "2027-01-05",
        ),
    ] {
        for is_online in [true, false] {
            let name = format!("{until} {patch} {save:?} online={is_online}");
            let last = last_day_after_a_save(until, patch.clone(), save, is_online);
            assert_eq!(last, wanted, "{name}");
        }
    }
}

/// The editor shows the first removed day as the end. The user selects the real last day, and
/// another client gives the series a later end.
#[test]
fn an_end_that_the_user_selects_stays_if_it_changes_no_day() {
    let later = json!({"recurrenceRule/until": "2027-01-05T10:00:00"});
    let moved = json!({
        "start": "2026-12-28T14:00:00",
        "recurrenceRule/until": "2027-01-05T14:00:00",
    });
    for (patch, is_online) in [(&later, true), (&moved, true), (&moved, false)] {
        let save = ["10", "20261230T090000Z"];
        let last = last_day_after_a_save("2026-12-31T09:59:59", patch.clone(), save, is_online);
        assert_eq!(last, "2026-12-30", "{patch} online={is_online}");
    }
}

/// Another client moved the series, and the user selects another end in an older editor.
#[test]
fn an_end_from_an_open_editor_stays_after_a_move() {
    for hour in ["08", "14"] {
        let patch = json!({
            "start": format!("2026-12-28T{hour}:00:00"),
            "recurrenceRule/until": format!("2026-12-31T{hour}:00:00"),
        });
        for (end, wanted) in [
            ("20261230T090000Z", "2026-12-30"),
            ("20270102T090000Z", "2027-01-02"),
        ] {
            for is_online in [true, false] {
                let name = format!("{hour} {end} online={is_online}");
                let save = ["10", end];
                let until = "2026-12-31T10:00:00";
                let last = last_day_after_a_save(until, patch.clone(), save, is_online);
                assert_eq!(last, wanted, "{name}");
            }
        }
    }
}

/// The user selects another time zone, and another client gives the series a later end.
#[test]
fn a_series_in_another_time_zone_keeps_the_later_end_of_another_client() {
    for is_online in [true, false] {
        let until = json!({"until": "2026-12-31T09:59:59"});
        let (fixture, id) = with_series(ZONES[0], until, json!({}));
        let edited = saved_in_editor(&fixture, 14, "20261231T050000Z", "New");
        let times = ["DTSTART;TZID=Europe/Berlin", "DTEND;TZID=Europe/Berlin"];
        let edited = times.iter().fold(edited, |edited, time| {
            edited.replace(time, &time.replace("Europe/Berlin", "Asia/Tokyo"))
        });
        assert!(edited.contains("DTSTART;TZID=Asia/Tokyo"), "{edited}");
        let patch = json!({"recurrenceRule/until": "2027-01-05T10:00:00"});
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();
        fixture.set_online(is_online);
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "New");
        assert_eq!(event["timeZone"], "Asia/Tokyo", "online={is_online}");
        let until = &event["recurrenceRule"]["until"];
        assert_eq!(until, "2027-01-05T14:00:00", "online={is_online}");
    }
}

/// The end that the editor writes is no change of the user, but the interval is one.
#[test]
fn a_new_interval_reaches_the_server_if_another_client_changed_the_end() {
    let until = json!({"until": "2026-12-31T10:00:00"});
    let (fixture, id) = with_series(ZONES[0], until, json!({}));
    let edited = saved_in_editor(&fixture, 10, "20261231T090000Z", "New");
    let edited = edited.replace("FREQ=DAILY", "FREQ=DAILY;INTERVAL=2");
    let patch = json!({"recurrenceRule/until": "2027-01-05T10:00:00"});
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.upload_and_refresh();
    fixture.modify_all(&edited).unwrap();
    let event = on_server(&fixture, "New");
    assert_eq!(event["recurrenceRule"]["interval"], 2, "{event}");
}

/// The cache keeps 4 versions of an event. An older editor must not write its old values.
#[test]
fn an_editor_from_before_the_kept_versions_does_not_write_its_old_values() {
    for has_changed_day in [false, true] {
        let overrides = match has_changed_day {
            true => json!({"2027-01-01T10:00:00": {"title": "Own"}}),
            false => json!({}),
        };
        let (fixture, id) = with_series(Some("Europe/Berlin"), json!({"count": 9}), overrides);
        let editor = row(&fixture);
        let account = fixture.server.account_id();
        for priority in 1..=5 {
            let patch = json!({"priority": priority, "description": "Newer"});
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
        }
        let before = on_server(&fixture, "Daily");
        let edited = editor.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT");
        let saved = fixture.modify_all(&edited);
        assert_eq!(on_server(&fixture, "Daily"), before, "{has_changed_day}");
        assert!(saved.is_err(), "{has_changed_day}");
    }
}

/// How the editor of the occurrence on `day` shows the series `title`, with its rule.
fn occurrence_in_editor(fixture: &Fixture, title: &str, zone: &str, day: &str) -> String {
    let shown = row_of(fixture, title).replace("\r\n ", "");
    let id = time_line("RECURRENCE-ID", zone, day, 10);
    let shown = from_day(&shown, zone, day, 10);
    shown.replacen("SUMMARY:", &format!("{id}SUMMARY:"), 1)
}

/// The editor of an occurrence is open while another client moves the series. The user then
/// saves with "This and Future".
#[test]
fn an_open_editor_makes_a_later_series_at_the_time_of_a_moved_one() {
    let berlin = "Europe/Berlin";
    for (to, hour, day, id_in_utc, own_hour, is_online) in [
        (berlin, 14, "20261231", None, None, true),
        ("Asia/Tokyo", 20, "20261231", Some("T090000Z"), None, false),
        ("", 14, "20261231", None, None, true),
        ("all day", 0, "20261231", None, None, true),
        // The user selects a different time in the editor.
        ("Asia/Tokyo", 20, "20261231", None, Some(16), true),
        // Only the time zone is new.
        ("Asia/Tokyo", 10, "20261228", None, Some(16), false),
        // From the first occurrence on, the series stays one event.
        (berlin, 14, "20261228", Some("T090000Z"), None, true),
    ] {
        let name = format!("{to:?} {hour} {day} {id_in_utc:?} {own_hour:?} {is_online}");
        let days = |hour: u32| {
            json!({
                format!("2027-01-02T{hour:02}:00:00"): {"excluded": true},
                format!("2027-01-03T{hour:02}:00:00"): {"title": "Own"},
            })
        };
        let (fixture, id) = with_series(Some(berlin), json!({"count": 8}), days(10));
        let mut editor = occurrence_in_editor(&fixture, "Daily", berlin, day);
        if let Some(time) = id_in_utc {
            editor = with_utc_id(&editor, &format!("{day}{time}"));
        }

        let is_all_day = to == "all day";
        let zone = Some(to).filter(|zone| !zone.is_empty() && !is_all_day);
        let mut patch = json!({
            "start": format!("2026-12-28T{hour:02}:00:00"),
            "timeZone": zone,
            "description": "Theirs",
            "recurrenceOverrides": days(hour),
        });
        if is_all_day {
            patch["showWithoutTime"] = json!(true);
            patch["duration"] = json!("P1D");
        }
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();

        fixture.set_online(is_online);
        let mut edited = editor.replace("SUMMARY:Daily", "SUMMARY:Later");
        if let Some(own) = own_hour {
            let time = |name: &str, hour| time_line(name, berlin, day, hour);
            let old = [time("DTSTART", 10), time("DTEND", 11)];
            let new = [time("DTSTART", own), time("DTEND", own + 1)];
            for (old, new) in old.iter().zip(&new) {
                assert!(edited.contains(old), "{name}: {edited}");
                edited = edited.replace(old, new);
            }
        }
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&edited, scope).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let is_first = day == "20261228";
        let (new_hour, zone) = match own_hour {
            Some(own) => (own, Some(berlin)),
            None => (hour, zone),
        };
        let later = on_server(&fixture, "Later");
        let first_day = if is_first { "2026-12-28" } else { "2026-12-31" };
        let start = format!("{first_day}T{new_hour:02}:00:00");
        assert_eq!(later["start"], start, "{name}: {later}");
        assert_eq!(later["timeZone"], json!(zone), "{name}: {later}");
        assert_eq!(later["description"], "Theirs", "{name}: {later}");
        let is_whole_day = later["showWithoutTime"] == true;
        assert_eq!(is_whole_day, is_all_day, "{name}: {later}");
        let mut wanted = days(new_hour);
        let count = if is_first { 8 } else { 5 };
        if !is_first {
            // As the local calendar of EDS, the new series has no changed days.
            wanted
                .as_object_mut()
                .unwrap()
                .retain(|_, day| day["excluded"] == true);
        }
        assert_eq!(later["recurrenceRule"]["count"], count, "{name}: {later}");
        assert_eq!(later["recurrenceOverrides"], wanted, "{name}: {later}");

        let state = fixture.server.state();
        let state = state.lock().unwrap();
        let events = &state.account(&account).unwrap().calendar_events;
        assert_eq!(
            events.iter().count(),
            if is_first { 1 } else { 2 },
            "{name}"
        );
        if !is_first {
            let event = serde_json::to_value(events.get(&id).unwrap()).unwrap();
            assert_eq!(event["recurrenceRule"]["count"], 3, "{name}: {event}");
            let days = &event["recurrenceOverrides"];
            let is_empty = days.as_object().is_none_or(|days| days.is_empty());
            assert!(is_empty, "{name}: {event}");
        }
    }
}

/// As above, but the user moves a new series offline, before or after its upload.
#[test]
fn an_open_editor_makes_a_later_series_after_an_offline_move_of_a_new_one() {
    let berlin = "Europe/Berlin";
    for (from, to, hour, is_uploaded) in [
        (berlin, berlin, 14, false),
        (berlin, "Asia/Tokyo", 20, true),
        ("", "", 14, true),
    ] {
        let name = format!("{from:?} {to:?} {hour} {is_uploaded}");
        let fixture = with_new_series(from);
        let editor = occurrence_in_editor(&fixture, "Later", from, "20270101");
        let moved = from_day(&row_of(&fixture, "Later"), to, "20261230", hour);
        fixture.modify_all(&moved).unwrap();
        if is_uploaded {
            fixture.set_online(true);
            fixture.upload_and_refresh();
        }
        let edited = editor.replace("SUMMARY:Later", "SUMMARY:Last");
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&edited, scope).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let at = |day: &str| format!("{day}T{hour:02}:00:00");
        let last = on_server(&fixture, "Last");
        assert_eq!(last["start"], at("2027-01-01"), "{name}: {last}");
        let zone = Some(to).filter(|zone| !zone.is_empty());
        assert_eq!(last["timeZone"], json!(zone), "{name}: {last}");
        assert_eq!(last["recurrenceRule"]["count"], 4, "{name}: {last}");
        let later = on_server(&fixture, "Later");
        assert_eq!(later["start"], at("2026-12-30"), "{name}: {later}");
        assert_eq!(later["recurrenceRule"]["count"], 2, "{name}: {later}");
        let wanted = json!({at("2026-12-31"): {"excluded": true}});
        assert_eq!(later["recurrenceOverrides"], wanted, "{name}: {later}");
    }
}

/// The user makes two changes offline. The editor of the second one is older than the first one.
#[test]
fn an_end_from_an_open_editor_stays_after_an_offline_change() {
    // The last day before, the first change with its end, the second one with its end.
    for (until, first, second, wanted) in [
        // The new end is from the older editor.
        ("31T10:00:00", (14, "1231T130000Z"), (10, "1230T090000Z"), 3),
        ("31T09:59:59", (14, "1231T130000Z"), (10, "1230T090000Z"), 3),
        ("31T10:00:00", (8, "1231T070000Z"), (10, "1230T090000Z"), 3),
        // The new end is from the first change.
        ("31T10:00:00", (10, "1230T090000Z"), (8, "1231T070000Z"), 3),
        ("31T10:00:00", (10, "1230T090000Z"), (14, "1231T130000Z"), 3),
        ("31T09:59:59", (14, "1229T130000Z"), (10, "1231T090000Z"), 2),
        // Only the start changes.
        ("31T09:59:59", (14, "1231T130000Z"), (10, "1231T090000Z"), 3),
    ] {
        let name = format!("{until} {first:?} {second:?}");
        let until = json!({"until": format!("2026-12-{until}")});
        let (fixture, _) = with_series(ZONES[0], until, json!({}));
        let [(hour, end), (later_hour, later_end)] = [first, second];
        let of_year = |end: &str| format!("2026{end}");
        let older = saved_in_editor(&fixture, later_hour, &of_year(later_end), "New");
        fixture.set_online(false);
        let text = saved_in_editor(&fixture, hour, &of_year(end), "Daily");
        fixture.modify_all(&text).unwrap();
        fixture.modify_all(&older).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let event = on_server(&fixture, "New");
        let hour = if later_hour == 10 { hour } else { later_hour };
        assert_eq!(
            event["start"],
            format!("2026-12-28T{hour:02}:00:00"),
            "{name}"
        );
        let event: CalendarEvent = serde_json::from_value(event).unwrap();
        let of_rule = jmap_ical::event::RuleOccurrences::of(&event);
        let is_day = |day: &u32| of_rule.contains(&format!("2026-12-{day}T{hour:02}:00:00"));
        assert_eq!((28..=31).filter(is_day).count(), wanted, "{name}");
    }
}

/// The user selects an end offline, and then "all day" in an editor from before that.
#[test]
fn an_end_from_an_offline_change_stays_if_an_open_editor_selects_all_day() {
    for until in ["2026-12-31T10:00:00", "2026-12-31T09:59:59"] {
        let (fixture, _) = with_series(ZONES[0], json!({ "until": until }), json!({}));
        let older = saved_in_editor(&fixture, 10, "20261231", "New");
        let times = |line: &str| match line {
            _ if line.starts_with("DTSTART") => time_line("DTSTART", "all day", "20261228", 0),
            _ if is_end(line) => time_line("DTEND", "all day", "20261229", 0),
            _ => format!("{line}\r\n"),
        };
        let older: String = older.lines().map(times).collect();
        fixture.set_online(false);
        let text = saved_in_editor(&fixture, 10, "20261230T090000Z", "Daily");
        let text = text.replace("RRULE:FREQ=DAILY", "RRULE:FREQ=DAILY;INTERVAL=2");
        fixture.modify_all(&text).unwrap();
        fixture.modify_all(&older).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "New");
        assert_eq!(event["showWithoutTime"], true, "{until}");
        let rule = &event["recurrenceRule"];
        assert_eq!(rule["interval"], 2, "{until}: {rule}");
        let last = rule["until"].as_str().unwrap();
        assert_eq!(&last[..10], "2026-12-30", "{until}: {rule}");
    }
}

/// The server has no length for the event. Evolution writes an end that is equal to the start.
#[test]
fn an_open_editor_of_a_series_with_no_length_keeps_the_time_of_another_client() {
    for is_online in [true, false] {
        let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), json!({}));
        let account = fixture.server.account_id();
        let update = |patch| {
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
        };
        update(json!({ "duration": null }));
        let start = time_line("DTSTART", "Europe/Berlin", "20261228", 10);
        let edited = row(&fixture).replace("SUMMARY:Daily", "SUMMARY:New");
        assert!(
            edited.contains(&start) && !edited.lines().any(is_end),
            "{edited}"
        );
        let end = start.replace("DTSTART", "DTEND");
        let edited = edited.replace(&start, &format!("{start}{end}"));
        update(json!({"start": "2026-12-28T14:00:00"}));
        fixture.set_online(is_online);
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "New");
        assert_eq!(event["start"], "2026-12-28T14:00:00", "online={is_online}");
    }
}

/// Offline, the save of such an editor is refused at once, so the earlier offline change stays.
#[test]
fn an_editor_from_before_the_kept_versions_keeps_an_earlier_offline_change() {
    for is_day in [false, true] {
        let (fixture, id) = with_series(Some("Europe/Berlin"), json!({"count": 9}), json!({}));
        let editor = row(&fixture);
        let account = fixture.server.account_id();
        for priority in 1..=5 {
            let patch = json!({"priority": priority});
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
        }
        fixture.set_online(false);
        if is_day {
            let edited = edited_day(&fixture, "20261229");
            fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        } else {
            let edited = row(&fixture).replace("END:VEVENT", "DESCRIPTION:Mine\r\nEND:VEVENT");
            fixture.modify_all(&edited).unwrap();
        }
        let edited = editor.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT");
        let saved = fixture.modify_all(&edited);

        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let title = &event["recurrenceOverrides"]["2026-12-29T10:00:00"]["title"];
        let is_kept = if is_day {
            title == "Own"
        } else {
            event["description"] == "Mine"
        };
        assert!(is_kept, "{is_day}: {event}");
        assert_eq!(event["priority"], 5, "{is_day}: {event}");
        assert!(saved.is_err(), "{is_day}: {event}");
        assert_eq!(fixture.notices(), Vec::<String>::new(), "{is_day}");
    }
}

/// A series that repeats each week goes to a different day of the week. A series of a different
/// client can have a rule that does not name the day.
#[test]
fn the_days_of_a_weekly_series_go_to_its_new_day_of_the_week() {
    for (names_day, to_start, hour, later) in [
        (false, "20261229", 14, 1),
        (true, "20261229", 10, 1),
        (false, "20261231", 10, 3),
        // The first day is also one week later.
        (true, "20270105", 10, 1),
        (true, "20261227", 14, -1),
        // The rule still names Monday, so the days stay.
        (true, "20261230", 14, 0),
    ] {
        for is_online in [true, false] {
            let name = format!("{names_day} {to_start} {hour} online={is_online}");
            let overrides = json!({
                "2027-01-11T10:00:00": {"excluded": true},
                "2027-01-18T10:00:00": {"title": "Own"},
                "2027-01-25T10:00:00": {"start": "2027-01-25T16:00:00"},
            });
            let mut rule = json!({"frequency": "weekly", "count": 6});
            if names_day {
                rule["byDay"] = json!([{"@type": "NDay", "day": "mo"}]);
            }
            let (fixture, _) = with_series(ZONES[0], rule, overrides);
            fixture.set_online(is_online);
            let new_day = match later {
                1 => "BYDAY=TU",
                -1 => "BYDAY=SU",
                _ => "BYDAY=MO",
            };
            let edited = from_day(&row(&fixture), "Europe/Berlin", to_start, hour);
            fixture
                .modify_all(&edited.replace("BYDAY=MO", new_day))
                .unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();

            let id = |day: i32| format!("2027-01-{:02}T{hour}:00:00", day + later);
            let event = on_server(&fixture, "Daily");
            let wanted = json!({
                id(11): {"excluded": true},
                id(18): {"title": "Own"},
                id(25): {"start": "2027-01-25T16:00:00"},
            });
            assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
            let rows = [18, 25].map(|day| id(day).replace(['-', ':'], ""));
            assert_rows(&fixture, &rows.each_ref().map(String::as_str), &name);
        }
    }
}

/// A series that repeats each second week goes to the weeks between, and a series that repeats each
/// second day goes to the days between. The two
/// numbers are the deleted and the changed day.
#[test]
fn the_days_of_a_series_with_an_interval_go_to_the_weeks_or_days_between() {
    let each_second_week = json!({"frequency": "weekly", "interval": 2, "count": 6});
    let each_second_day = json!({"frequency": "daily", "interval": 2, "count": 9});
    for (rule, to_start, hour, old_days, new_days) in [
        (&each_second_week, "20270104", 10, [11, 25], [18, 32]),
        (&each_second_week, "20261221", 14, [11, 25], [4, 18]),
        // The start is one day and one week later.
        (&each_second_week, "20270105", 10, [11, 25], [19, 33]),
        // Two weeks later, the series still has these days.
        (&each_second_week, "20270111", 10, [25, 39], [25, 39]),
        (&each_second_day, "20261229", 10, [3, 5], [4, 6]),
        (&each_second_day, "20261230", 14, [3, 5], [3, 5]),
    ] {
        for is_online in [true, false] {
            let name = format!("{rule} {to_start} online={is_online}");
            let id = |day: u32, hour: u32| match day {
                32.. => format!("2027-02-{:02}T{hour}:00:00", day - 31),
                _ => format!("2027-01-{day:02}T{hour}:00:00"),
            };
            let days = |[deleted, changed]: [u32; 2], hour| {
                json!({
                    id(deleted, hour): {"excluded": true},
                    id(changed, hour): {"title": "Own"},
                })
            };
            let (fixture, _) = with_series(ZONES[0], rule.clone(), days(old_days, 10));
            fixture.set_online(is_online);
            let edited = from_day(&row(&fixture), "Europe/Berlin", to_start, hour);
            fixture.modify_all(&edited).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();

            let event = on_server(&fixture, "Daily");
            let wanted = days(new_days, hour);
            assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
            let row = id(new_days[1], hour).replace(['-', ':'], "");
            assert_rows(&fixture, &[row.as_str()], &name);
        }
    }
}

/// The rule of a weekly series on Monday, or on Tuesday after its move by `later`.
fn weekly_rule(names_day: bool, later: u32) -> Value {
    if names_day {
        let day = ["mo", "tu"][later as usize];
        json!({"frequency": "weekly", "count": 6, "byDay": [{"@type": "NDay", "day": day}]})
    } else {
        json!({"frequency": "weekly", "until": format!("2027-02-0{}T10:00:00", 1 + later)})
    }
}

/// The deleted and the changed day of a weekly series, `later` days after Monday.
fn weekly_days(later: u32, title: &str) -> Value {
    json!({
        format!("2027-01-{}T10:00:00", 11 + later): {"excluded": true},
        format!("2027-01-{}T10:00:00", 18 + later): {"title": title},
    })
}

/// Another client moves a weekly series to Tuesday. The user has an editor from before that, or
/// changes a day offline.
#[test]
fn a_day_of_a_weekly_series_that_another_client_moved_goes_with_it() {
    for (names_day, is_changed, is_online) in [
        (true, false, true),
        (true, true, false),
        (false, true, true),
        (false, false, false),
    ] {
        let name = format!("{names_day} {is_changed} online={is_online}");
        let (fixture, id) = with_series(ZONES[0], weekly_rule(names_day, 0), weekly_days(0, "Own"));
        let day = if is_changed { "20270118" } else { "20270125" };
        let editor = occurrence_in_editor(&fixture, "Daily", "Europe/Berlin", day);
        let mut rule = weekly_rule(names_day, 1);
        rule["@type"] = json!("RecurrenceRule");
        let patch = json!({
            "start": "2026-12-29T10:00:00",
            "recurrenceRule": rule,
            "recurrenceOverrides": weekly_days(1, "Own"),
        });
        let move_series = || {
            let account = fixture.server.account_id();
            fixture.client.event_update(&account, &id, patch).unwrap();
        };
        fixture.set_online(is_online);
        let edited = editor.replace("SUMMARY:Daily", "SUMMARY:Mine");
        if is_online {
            move_series();
            fixture.upload_and_refresh();
            fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        } else {
            fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            move_series();
            fixture.set_online(true);
        }
        fixture.upload_and_refresh();

        let mut wanted = weekly_days(1, if is_changed { "Mine" } else { "Own" });
        if !is_changed {
            wanted["2027-01-26T10:00:00"] = json!({"title": "Mine"});
        }
        let event = on_server(&fixture, "Daily");
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
    }
}

/// The user selects Tuesday for a weekly series with "This and Future".
#[test]
fn a_new_later_series_on_another_day_of_the_week_keeps_its_deleted_days() {
    for (names_day, hour, end, is_online) in [
        (true, 10, None, true),
        (false, 10, None, false),
        (false, 14, None, true),
        // The user selects an earlier end.
        (false, 14, Some("20270126"), true),
    ] {
        let name = format!("{names_day} {hour} {end:?} online={is_online}");
        let (fixture, _) = with_series(ZONES[0], weekly_rule(names_day, 0), weekly_days(0, "Own"));
        fixture.set_online(is_online);
        let berlin = "Europe/Berlin";
        let editor = occurrence_in_editor(&fixture, "Daily", berlin, "20270104");
        let edited = from_day(&editor, berlin, "20270105", hour);
        let edited = edited.replace("BYDAY=MO", "BYDAY=TU");
        let mut edited = edited.replace("SUMMARY:Daily", "SUMMARY:Later");
        if let Some(end) = end {
            assert!(edited.contains("UNTIL=20270201T090000Z"), "{edited}");
            edited = edited.replace("20270201T090000Z", &format!("{end}T130000Z"));
        }
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&edited, scope).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let later = on_server(&fixture, "Later");
        let at = |day: &str| format!("{day}T{hour}:00:00");
        let wanted = json!({at("2027-01-12"): {"excluded": true}});
        assert_eq!(later["recurrenceOverrides"], wanted, "{name}: {later}");
        if !names_day {
            let until = &later["recurrenceRule"]["until"];
            let last = end.map_or("2027-02-02", |_| "2027-01-26");
            assert_eq!(until, &at(last), "{name}: {later}");
        }
    }
}

/// No server has the weekly series yet when the user moves it to Tuesday.
#[test]
fn the_days_of_a_new_weekly_series_go_to_its_new_day_of_the_week() {
    let berlin = "Europe/Berlin";
    let fixture = Fixture::start();
    fixture.set_online(false);
    let [start, deleted] = ["20261228", "20270111"];
    let new = format!(
        "BEGIN:VEVENT\r\nUID:weekly-1\r\nDTSTAMP:20261201T000000Z\r\n{}{}SUMMARY:Daily\r\n\
         RRULE:FREQ=WEEKLY;COUNT=6;BYDAY=MO\r\n{}END:VEVENT\r\n",
        time_line("DTSTART", berlin, start, 10),
        time_line("DTEND", berlin, start, 11),
        time_line("EXDATE", berlin, deleted, 10),
    );
    fixture.save(&new, None).unwrap();
    rename_day(&fixture, "Daily", [berlin, "20270118"], 10);
    let edited = from_day(&row(&fixture), berlin, "20261229", 10);
    fixture
        .modify_all(&edited.replace("BYDAY=MO", "BYDAY=TU"))
        .unwrap();
    assert_rows(&fixture, &["20270119T100000"], "offline");
    fixture.set_online(true);
    fixture.upload_and_refresh();
    let event = on_server(&fixture, "Daily");
    assert_eq!(
        event["recurrenceOverrides"],
        weekly_days(1, "Own"),
        "{event}"
    );
}

/// The deleted and the changed day of a series go with its start to other days of its rule.
#[test]
fn the_days_of_a_monthly_or_yearly_series_go_with_its_start() {
    days_go_with_start(&[
        (
            "monthly",
            ["FREQ=MONTHLY"; 2],
            [
                ["20261228", "20270128", "20270328"],
                ["20261229", "20270129", "20270329"],
            ],
        ),
        (
            "day of the month",
            ["FREQ=MONTHLY;BYMONTHDAY=28", "FREQ=MONTHLY;BYMONTHDAY=2"],
            [
                ["20261228", "20270128", "20270328"],
                ["20270102", "20270202", "20270402"],
            ],
        ),
        (
            "third Tuesday",
            ["FREQ=MONTHLY;BYDAY=3TU", "FREQ=MONTHLY;BYDAY=2WE"],
            [
                ["20261215", "20270119", "20270316"],
                ["20261209", "20270113", "20270310"],
            ],
        ),
        (
            "yearly",
            ["FREQ=YEARLY"; 2],
            [
                ["20261228", "20271228", "20281228"],
                ["20261230", "20271230", "20281230"],
            ],
        ),
        (
            "two days of the week",
            ["FREQ=WEEKLY;BYDAY=MO,WE", "FREQ=WEEKLY;BYDAY=TU,TH"],
            [
                ["20261228", "20261230", "20270111"],
                ["20261229", "20261231", "20270112"],
            ],
        ),
    ]);
}

/// As above, for a series that repeats each second week on two days.
#[test]
fn the_days_of_each_second_week_go_with_the_start() {
    days_go_with_start(&[
        (
            "two days of each second week",
            [
                "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                "FREQ=WEEKLY;INTERVAL=2;BYDAY=TU,TH",
            ],
            [
                ["20261228", "20261230", "20270111"],
                ["20261229", "20261231", "20270112"],
            ],
        ),
        (
            "the weeks between",
            ["FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE"; 2],
            [
                ["20261228", "20261230", "20270111"],
                ["20270104", "20270106", "20270118"],
            ],
        ),
    ]);
}

/// The name of a series, its rule before and after a move, and its days: the start, a deleted day
/// and a changed day, before and after the move.
type Move = (&'static str, [&'static str; 2], [[&'static str; 3]; 2]);

/// Moves each series, and expects its deleted and its changed day on the new days.
fn days_go_with_start(series: &[Move]) {
    for (name, rules, [old, new]) in series {
        for (hour, is_online, is_new) in [
            (10, true, false),
            (14, false, false),
            (10, false, true),
            (14, false, true),
        ] {
            let name = format!("{name} {hour} online={is_online} new={is_new}");
            let berlin = "Europe/Berlin";
            let fixture = Fixture::start();
            fixture.set_online(!is_new);
            let text = format!(
                "BEGIN:VEVENT\r\nUID:series-1\r\nDTSTAMP:20261201T000000Z\r\n{}{}\
                 SUMMARY:Daily\r\nRRULE:{};COUNT=8\r\n{}END:VEVENT\r\n",
                time_line("DTSTART", berlin, old[0], 10),
                time_line("DTEND", berlin, old[0], 11),
                rules[0],
                time_line("EXDATE", berlin, old[1], 10),
            );
            fixture.save(&text, None).unwrap();
            rename_day(&fixture, "Daily", [berlin, old[2]], 10);
            if !is_new {
                fixture.upload_and_refresh();
            }
            fixture.set_online(is_online);
            let shown = row(&fixture).replace("\r\n ", "");
            let rule = shown
                .lines()
                .find(|line| line.starts_with("RRULE"))
                .unwrap();
            let edited = shown.replace(rule, &format!("RRULE:{};COUNT=8", rules[1]));
            let edited = from_day(&edited, berlin, new[0], hour);
            fixture.modify_all(&edited).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();
            assert_rows(&fixture, &[&format!("{}T{hour}0000", new[2])], &name);

            let event = on_server(&fixture, "Daily");
            let id = |day: &str| format!("{}-{}-{}T{hour}:00:00", &day[..4], &day[4..6], &day[6..]);
            let wanted = json!({id(new[1]): {"excluded": true}, id(new[2]): {"title": "Own"}});
            assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
            assert_eq!(event["start"], id(new[0]), "{name}");
        }
    }
}

/// Another client moves a monthly series while the editor of one day is open, or "This and
/// Future" moves the later days.
#[test]
fn an_edit_of_a_monthly_series_finds_its_days_after_a_move() {
    let berlin = "Europe/Berlin";
    let days = |day: u32, title: &str| {
        json!({
            format!("2027-02-{day}T10:00:00"): {"excluded": true},
            format!("2027-03-{day}T10:00:00"): {"title": title},
        })
    };
    let rule = |day: u32| json!({"@type": "RecurrenceRule", "frequency": "monthly", "until": format!("2027-06-{day}T10:00:00")});
    let (fixture, id) = with_series(ZONES[0], rule(20), json!({}));
    let account = fixture.server.account_id();
    let update = |patch| {
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();
    };
    let at = |day: u32| json!({"start": format!("2026-12-{day}T10:00:00"), "recurrenceRule": rule(day), "recurrenceOverrides": days(day, "Own")});
    update(at(20));
    let editor = occurrence_in_editor(&fixture, "Daily", berlin, "20270320");
    let later = occurrence_in_editor(&fixture, "Daily", berlin, "20270120");
    update(at(22));
    let edited = editor.replace("SUMMARY:Daily", "SUMMARY:Mine");
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    fixture.upload_and_refresh();
    let event = on_server(&fixture, "Daily");
    assert_eq!(event["recurrenceOverrides"], days(22, "Mine"), "{event}");

    for names_day in [false, true] {
        let mut series = at(20);
        let mut editor = later.replace("SUMMARY:Daily", "SUMMARY:Later");
        if names_day {
            series["recurrenceRule"]["byMonthDay"] = json!([20]);
            editor = editor.replace("FREQ=MONTHLY", "FREQ=MONTHLY;BYMONTHDAY=21");
        }
        update(series);
        let edited = from_day(&editor, berlin, "20270121", 10);
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&edited, scope).unwrap();
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Later");
        let wanted = json!({"2027-02-21T10:00:00": {"excluded": true}});
        assert_eq!(event["recurrenceOverrides"], wanted, "{names_day}: {event}");
        // With a new rule, the end is the one that the editor showed.
        let last = if names_day { 20 } else { 21 };
        let until = format!("2027-06-{last}T10:00:00");
        assert_eq!(event["recurrenceRule"]["until"], until, "{event}");
        let account = fixture.server.account_id();
        let id: Id = serde_json::from_value(event["id"].clone()).unwrap();
        fixture.client.event_destroy(&account, &id).unwrap();
        fixture.upload_and_refresh();
    }
}

/// An editor opens, another client changes the event, and the user changes the same property
/// offline. The save of the editor then keeps this offline change.
#[test]
fn an_editor_from_before_another_client_keeps_an_offline_change_after_that() {
    for scope in [None, Some(E_CAL_OBJ_MOD_THIS)] {
        let (fixture, id) = with_series(ZONES[0], json!({"count": 9}), json!({}));
        let shown = |is_changed: bool| match (scope, is_changed) {
            (None, _) => row(&fixture),
            (_, false) => occurrence_in_editor(&fixture, "Daily", "Europe/Berlin", "20261230"),
            (_, true) => occurrence_in_editor(&fixture, "Theirs", "Europe/Berlin", "20261230"),
        };
        let save = |text: &str| match scope {
            None => fixture.modify_all(text).map(drop),
            scope => fixture.save(text, scope).map(drop),
        };
        let editor = shown(false);
        let account = fixture.server.account_id();
        let patch = json!({"title": "Theirs"});
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();

        fixture.set_online(false);
        save(&shown(true).replace("SUMMARY:Theirs", "SUMMARY:Mine")).unwrap();
        save(&editor.replace("END:VEVENT", "LOCATION:Room\r\nEND:VEVENT")).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let title = if scope.is_none() { "Mine" } else { "Theirs" };
        let event = on_server(&fixture, title);
        let own = &event["recurrenceOverrides"]["2026-12-30T10:00:00"];
        let changed = if scope.is_none() { &event } else { own };
        assert_eq!(changed["title"], "Mine", "{scope:?}: {event}");
        assert!(changed.to_string().contains("Room"), "{scope:?}: {event}");
        assert_eq!(fixture.notices(), Vec::<String>::new(), "{scope:?}");
    }
}

/// Another client changes the title while an editor is open. A later offline change of another
/// property does not give the title of this editor priority over the one of the other client.
#[test]
fn an_offline_change_keeps_the_title_of_another_client_from_an_older_editor() {
    for (priority, title, wanted) in [
        ("PRIORITY:3\r\n", "Theirs", "Theirs"),
        ("PRIORITY:3\r\n", "Mine", "Older"),
        ("", "Mine", "Older"),
    ] {
        let (fixture, id) = with_series(ZONES[0], json!({"count": 9}), json!({}));
        let editor = row(&fixture);
        let account = fixture.server.account_id();
        let patch = json!({"title": "Theirs"});
        fixture.client.event_update(&account, &id, patch).unwrap();
        fixture.upload_and_refresh();

        fixture.set_online(false);
        let change = row(&fixture)
            .replace("SUMMARY:Theirs", &format!("SUMMARY:{title}"))
            .replace("END:VEVENT", &format!("{priority}END:VEVENT"));
        fixture.modify_all(&change).unwrap();
        let edited = editor.replace("SUMMARY:Daily", "SUMMARY:Older");
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let event = on_server(&fixture, wanted);
        assert_eq!(event["priority"] == 3, !priority.is_empty(), "{event}");
    }
}

/// The user changes one day from an older editor. A new title of the series is no change of this
/// day, but a new title of the day is one.
#[test]
fn an_older_editor_of_a_day_keeps_only_the_title_that_another_client_gave_to_this_day() {
    let day = "2026-12-30T10:00:00";
    for (patch, wanted) in [
        (json!({"title": "Theirs"}), "Older"),
        (
            json!({"recurrenceOverrides": {day: {"title": "Theirs"}}}),
            "Theirs",
        ),
    ] {
        let (fixture, id) = with_series(ZONES[0], json!({"count": 9}), json!({}));
        let in_editor =
            |title: &str| occurrence_in_editor(&fixture, title, "Europe/Berlin", "20261230");
        let editor = in_editor("Daily");
        let account = fixture.server.account_id();
        fixture
            .client
            .event_update(&account, &id, patch.clone())
            .unwrap();
        fixture.upload_and_refresh();

        fixture.set_online(false);
        let series = if patch["title"].is_null() {
            "Daily"
        } else {
            "Theirs"
        };
        let shown = in_editor(series).replace(&format!("SUMMARY:{series}"), "SUMMARY:Theirs");
        let change = shown.replace("END:VEVENT", "PRIORITY:3\r\nEND:VEVENT");
        let scope = Some(E_CAL_OBJ_MOD_THIS);
        fixture.save(&change, scope).unwrap();
        let edited = editor.replace("SUMMARY:Daily", "SUMMARY:Older");
        fixture.save(&edited, scope).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let own = &on_server(&fixture, series)["recurrenceOverrides"][day];
        assert_eq!(*own, json!({"title": wanted, "priority": 3}), "{patch}");
    }
}

/// The text of an editor of the series in which the user selected `zone` and a new title.
fn in_zone_of_editor(fixture: &Fixture, zone: &str) -> String {
    let shown = row(fixture);
    let lines = shown.lines().map(|line| match line {
        _ if line.starts_with("DTSTART") || is_end(line) => line.replace("Europe/Berlin", zone),
        _ => line.replace("SUMMARY:Daily", "SUMMARY:New"),
    });
    lines.collect::<Vec<_>>().join("\r\n") + "\r\n"
}

/// Opens an editor of the whole series, and lets another client make the change `theirs`.
/// The user then selects the zone `zone` and saves. The result is the event on the server.
///
/// If `has_seen` is not set, the user saves offline, before the calendar shows that change.
fn save_in_new_zone(own: &Value, theirs: Value, zone: &str, has_seen: bool) -> Value {
    let days = json!({
        "2026-12-29T10:00:00": own,
        "2026-12-30T10:00:00": {"excluded": true},
        // An additional day keeps its time.
        "2027-01-20T12:00:00": {"title": "More"},
    });
    let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), days);
    let edited = in_zone_of_editor(&fixture, zone);
    let keeps_added_day = theirs.get("recurrenceOverrides").is_none();
    fixture.set_online(has_seen);
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, &id, theirs).unwrap();
    if has_seen {
        fixture.upload_and_refresh();
    }
    fixture.modify_all(&edited).unwrap();
    fixture.set_online(true);
    fixture.upload_and_refresh();
    assert_eq!(fixture.notices(), Vec::<String>::new());
    let mut event = on_server(&fixture, "New");
    let days = event["recurrenceOverrides"].as_object_mut().unwrap();
    if keeps_added_day {
        let more = days.iter().find(|(id, _)| id.starts_with("2027")).unwrap();
        let start = "2027-01-20T12:00:00";
        let wanted = json!({"title": "More", "start": start, "timeZone": "Europe/Berlin"});
        assert_eq!(more.1, &wanted);
    }
    days.retain(|id, _| id.starts_with("2026"));
    event
}

/// A value that another client gave the series is no value of the changed day.
#[test]
fn a_new_zone_in_an_open_editor_gives_a_changed_day_no_value_of_the_series() {
    let place = json!({"l1": {"@type": "Location", "name": "Room"}});
    for theirs in [
        json!({"description": "Theirs", "color": "blue", "locations": place}),
        json!({"duration": "PT2H", "keywords": {"Theirs": true}}),
    ] {
        for zone in ["Asia/Tokyo", "Pacific/Auckland"] {
            for has_seen in [true, false] {
                let name = format!("{theirs} {zone} {has_seen}");
                let own = json!({"title": "Two"});
                let event = save_in_new_zone(&own, theirs.clone(), zone, has_seen);
                let wanted = json!({
                    "2026-12-29T10:00:00": own,
                    "2026-12-30T10:00:00": {"excluded": true},
                });
                assert_eq!(event["timeZone"], zone, "{name}");
                assert_eq!(event["recurrenceOverrides"], wanted, "{name}");
                for (field, value) in theirs.as_object().unwrap() {
                    assert_eq!(&event[field], value, "{name}");
                }
            }
        }
    }
}

/// The user did not change this day, so the change of the other client stays.
#[test]
fn a_new_zone_keeps_the_day_that_another_client_changed() {
    let day = |field: &str| format!("recurrenceOverrides/2026-12-29T10:00:00{field}");
    let at = |hour: u32| format!("2026-12-29T{hour}:00:00");
    let own = json!({"title": "Two", "start": at(12)});
    let after = |title: &str, hour: u32| json!({"title": title, "start": at(hour), "timeZone": "Europe/Berlin"});
    for (theirs, wanted) in [
        (json!({day("/title"): "Theirs"}), after("Theirs", 12)),
        (json!({day("/start"): at(16)}), after("Two", 16)),
        (
            json!({day(""): {"excluded": true}}),
            json!({"excluded": true}),
        ),
        (json!({day(""): null}), Value::Null),
    ] {
        for has_seen in [true, false] {
            let event = save_in_new_zone(&own, theirs.clone(), "Asia/Tokyo", has_seen);
            let days = &event["recurrenceOverrides"];
            let name = format!("{theirs} {has_seen}: {event}");
            assert_eq!(days[at(10)], wanted, "{name}");
            let is_reset = wanted.is_null();
            assert_eq!(
                days.as_object().unwrap().len(),
                2 - usize::from(is_reset),
                "{name}"
            );
        }
    }
}

/// The zone of the other client stays, so the days have their ids in that zone.
#[test]
fn the_days_follow_the_zone_of_another_client_if_the_one_of_the_user_does_not_count() {
    for (zone, theirs) in [
        ("Pacific/Auckland", "Asia/Tokyo"),
        ("Asia/Tokyo", "America/New_York"),
    ] {
        for hour in [10, 14] {
            let at = |day: u32| format!("2026-12-{day}T{hour}:00:00");
            let days = json!({at(29): {"title": "Theirs"}, at(30): {"excluded": true}});
            let patch =
                json!({"timeZone": theirs, "start": at(28), "recurrenceOverrides": days.clone()});
            let event = save_in_new_zone(&json!({"title": "Two"}), patch, zone, false);
            assert_eq!(event["timeZone"], theirs, "{event}");
            assert_eq!(event["start"], at(28), "{event}");
            assert_eq!(event["recurrenceOverrides"], days, "{event}");
        }
    }
}

/// Another client moves a day that has the time of the series, or an additional day.
#[test]
fn a_new_zone_keeps_the_time_that_another_client_gave_a_day() {
    for is_online in [true, false] {
        let days = json!({
            "2026-12-29T10:00:00": {"title": "Two"},
            "2027-01-20T12:00:00": {"title": "More"},
        });
        let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), days);
        let edited = in_zone_of_editor(&fixture, "Asia/Tokyo");
        // Online, the calendar did not see the change of the other client yet.
        fixture.set_online(is_online);
        let path = |day: &str| format!("recurrenceOverrides/{day}:00:00/start");
        let theirs = json!({
            path("2026-12-29T10"): "2026-12-29T16:00:00",
            path("2027-01-20T12"): "2027-01-20T16:00:00",
        });
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, theirs).unwrap();
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "New");
        let day = |title: &str, start: &str| json!({"title": title, "start": start, "timeZone": "Europe/Berlin"});
        let wanted = json!({
            "2026-12-29T10:00:00": day("Two", "2026-12-29T16:00:00"),
            "2027-01-20T20:00:00": day("More", "2027-01-20T16:00:00"),
        });
        assert_eq!(event["recurrenceOverrides"], wanted, "{is_online}: {event}");
    }
}

/// Offline, the user changes a day and then the time zone of the series.
#[test]
fn a_new_zone_keeps_the_day_that_the_user_changed_before() {
    for (theirs, zone) in [
        (json!({"description": "Theirs"}), "Asia/Tokyo"),
        (json!({"timeZone": "America/New_York"}), "America/New_York"),
    ] {
        let days = json!({"2026-12-29T10:00:00": {"title": "Two"}});
        let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), days);
        fixture.set_online(false);
        let mut rows = fixture.backend.cached_components().into_values();
        let day = rows.find(|row| row.contains("SUMMARY:Two")).unwrap();
        let day = day.replace("SUMMARY:Two", "SUMMARY:Mine");
        fixture.save(&day, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, theirs).unwrap();
        let edited = in_zone_of_editor(&fixture, "Asia/Tokyo");
        fixture.modify_all(&edited).unwrap();
        fixture.set_online(true);
        let event = on_server(&fixture, "New");
        assert_eq!(event["timeZone"], zone, "{event}");
        let wanted = json!({"2026-12-29T10:00:00": {"title": "Mine"}});
        assert_eq!(event["recurrenceOverrides"], wanted, "{event}");
    }
}

/// The days on the server after a new zone, without the changed regular one. The event has an
/// additional day with no change of its own.
///
/// The user opens the editor, another client makes the change `theirs`, and the user saves
/// offline, before the calendar shows that change.
fn added_days_in_tokyo(theirs: Value) -> Value {
    let days = json!({"2026-12-29T10:00:00": {"title": "Two"}, "2027-01-20T12:00:00": {}});
    let (fixture, id) = with_series(ZONES[0], json!({"count": 5}), days);
    let edited = in_zone_of_editor(&fixture, "Asia/Tokyo");
    fixture.set_online(false);
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, &id, theirs).unwrap();
    fixture.modify_all(&edited).unwrap();
    fixture.set_online(true);
    fixture.upload_and_refresh();
    let mut event = on_server(&fixture, "New");
    assert_eq!(event["timeZone"], "Asia/Tokyo");
    let days = event["recurrenceOverrides"].as_object_mut().unwrap();
    let changed = days.remove("2026-12-29T10:00:00");
    assert_eq!(changed, Some(json!({"title": "Two"})));
    event["recurrenceOverrides"].take()
}

/// An additional day of another client stays at the same instant, and a deleted one stays deleted.
#[test]
fn a_new_zone_keeps_the_additional_days_of_another_client() {
    let day = |day: &str| format!("recurrenceOverrides/2027-01-{day}:00:00");
    let at = |title: &str, start: &str| json!({"title": title, "start": start, "timeZone": "Europe/Berlin"});
    let in_tokyo = json!({
        "2026-12-29T10:00:00": {"title": "Two"},
        "2027-01-20T20:00:00": {},
        "2027-01-21T03:00:00": {"title": "Theirs"},
    });
    for (theirs, wanted) in [
        (
            json!({day("21T03"): {"title": "Theirs"}}),
            json!({"2027-01-20T20:00:00": {}, "2027-01-21T11:00:00": at("Theirs", "2027-01-21T03:00:00")}),
        ),
        (
            json!({day("21T03"): {}}),
            json!({"2027-01-20T20:00:00": {}, "2027-01-21T11:00:00": {}}),
        ),
        // This id is the new id of the day of the user.
        (
            json!({day("20T20"): {"title": "Theirs"}}),
            json!({"2027-01-20T20:00:00": {}, "2027-01-21T04:00:00": at("Theirs", "2027-01-20T20:00:00")}),
        ),
        (json!({day("20T12"): null}), json!({})),
        (
            json!({day("20T12"): {"title": "Theirs"}}),
            json!({"2027-01-20T20:00:00": at("Theirs", "2027-01-20T12:00:00")}),
        ),
        // The rule gives this day, so it follows the series.
        (
            json!({"recurrenceOverrides/2026-12-30T10:00:00": {"title": "Theirs"}}),
            json!({"2026-12-30T10:00:00": {"title": "Theirs"}, "2027-01-20T20:00:00": {}}),
        ),
        // The other client selected the same zone.
        (
            json!({"timeZone": "Asia/Tokyo", "recurrenceOverrides": in_tokyo}),
            json!({"2027-01-20T20:00:00": {}, "2027-01-21T03:00:00": {"title": "Theirs"}}),
        ),
    ] {
        let days = added_days_in_tokyo(theirs.clone());
        assert_eq!(days, wanted, "{theirs}");
    }
}

/// The editor of a day is open while another client gives the series the zone UTC. In UTC, the new
/// id of the day is then at the same instant as the old one.
#[test]
fn an_open_editor_of_a_day_follows_a_series_that_goes_to_utc() {
    let berlin = "Europe/Berlin";
    for (is_online, in_utc, is_changed) in [
        (true, false, false),
        (true, true, true),
        (false, false, true),
        (false, true, false),
    ] {
        let name = format!("online={is_online} {in_utc} {is_changed}");
        let own = |hour: u32| match is_changed {
            true => json!({format!("2026-12-30T{hour:02}:00:00"): {"priority": 3}}),
            false => json!({}),
        };
        let (fixture, id) = with_series(Some(berlin), json!({"count": 9}), own(10));
        let mut rows = fixture.backend.cached_components().into_values();
        let day = rows.find(|row| row.contains("RECURRENCE-ID"));
        let editor =
            day.unwrap_or_else(|| occurrence_in_editor(&fixture, "Daily", berlin, "20261230"));
        let mut edited = editor.replace("SUMMARY:Daily", "SUMMARY:Mine");
        if in_utc {
            let id = time_line("RECURRENCE-ID", berlin, "20261230", 10);
            assert!(edited.contains(&id), "{edited}");
            edited = edited.replace(&id, "RECURRENCE-ID:20261230T090000Z\r\n");
        }
        let mut theirs = json!({"start": "2026-12-28T09:00:00", "timeZone": "Etc/UTC"});
        if is_changed {
            theirs["recurrenceOverrides"] = own(9);
        }
        let account = fixture.server.account_id();
        fixture.client.event_update(&account, &id, theirs).unwrap();
        fixture.upload_and_refresh();
        fixture.set_online(is_online);
        fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, "Daily");
        let mut wanted = json!({"title": "Mine"});
        if is_changed {
            wanted["priority"] = json!(3);
        }
        let wanted = json!({"2026-12-30T09:00:00": wanted});
        assert_eq!(event["recurrenceOverrides"], wanted, "{name}: {event}");
    }
}

/// The editor of a day is open while another client moves the series. Offline, the user changes
/// that day in a second window, and then saves the first editor.
#[test]
fn an_editor_from_before_a_move_keeps_the_offline_change_of_the_day() {
    let berlin = "Europe/Berlin";
    let room = json!({"l1": {"@type": "Location", "name": "Room"}});
    for (zone, hour, own_day) in [
        (berlin, 12, false),
        (berlin, 12, true),
        ("Asia/Tokyo", 10, false),
        ("Asia/Tokyo", 18, true),
        ("Asia/Tokyo", 20, false),
    ] {
        for (own_hour, in_utc) in [
            (None, false),
            (None, true),
            (Some(16), false),
            (Some(16), true),
        ] {
            let name = format!("{zone} {hour} {own_day} {own_hour:?} {in_utc}");
            let at = |day: u32, hour: u32| format!("2026-12-{day}T{hour:02}:00:00");
            let own = json!({"locations": room, "start": at(30, 13), "timeZone": berlin});
            let days = |hour: u32| match own_day {
                true => json!({at(30, hour): own}),
                false => json!({}),
            };
            let (fixture, id) = with_series(Some(berlin), json!({"count": 9}), days(10));
            let mut rows = fixture.backend.cached_components().into_values();
            let day = rows.find(|row| row.contains("RECURRENCE-ID"));
            let editor =
                day.unwrap_or_else(|| occurrence_in_editor(&fixture, "Daily", berlin, "20261230"));
            let mut theirs = json!({"start": at(28, hour), "timeZone": zone});
            if own_day {
                theirs["recurrenceOverrides"] = days(hour);
            }
            let account = fixture.server.account_id();
            fixture.client.event_update(&account, &id, theirs).unwrap();
            fixture.upload_and_refresh();
            fixture.set_online(false);
            let mut rows = fixture.backend.cached_components().into_values();
            let day = rows.find(|row| row.contains("RECURRENCE-ID"));
            let now = day.unwrap_or_else(|| {
                let shown = occurrence_in_editor(&fixture, "Daily", zone, "20261230");
                let end = format!("T{:02}0000", hour + 1);
                let shown = shown.replace("T110000", &end);
                shown.replace("T100000", &format!("T{hour:02}0000"))
            });
            let end = "END:VEVENT";
            let now = now.replace(end, "PRIORITY:3\r\nEND:VEVENT");
            fixture.save(&now, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            let mut edited = editor.replace(end, "DESCRIPTION:Mine\r\nEND:VEVENT");
            if let Some(hour) = own_hour {
                let lines = edited.lines().filter(|line| !line.starts_with("DURATION"));
                let lines = lines.map(|line| match line {
                    _ if line.starts_with("DTSTART") => {
                        time_line("DTSTART", berlin, "20261230", hour)
                    }
                    _ if line.starts_with("DTEND") => String::new(),
                    _ => format!("{line}\r\n"),
                });
                let new_end = time_line("DTEND", berlin, "20261230", hour + 1);
                edited = lines
                    .collect::<String>()
                    .replace(end, &format!("{new_end}{end}"));
            }
            // Evolution can name the day by its time in UTC.
            let id = time_line("RECURRENCE-ID", berlin, "20261230", 10);
            assert!(edited.contains(&id), "{edited}");
            if in_utc {
                edited = edited.replace(&id, "RECURRENCE-ID:20261230T090000Z\r\n");
            }
            // The user removes the place of this day.
            let has_place = own_hour.is_some();
            if !has_place {
                edited = edited.replace("LOCATION;X-JMAP-KEY=l1:Room\r\n", "");
            }
            fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();
            let event = on_server(&fixture, "Daily");
            let mut wanted = json!({"priority": 3, "description": "Mine"});
            if own_day && has_place {
                wanted["locations"] = room.clone();
            }
            let days = event["recurrenceOverrides"].as_object().unwrap();
            assert_eq!(days.len(), 1, "{name}: {event}");
            let mut day = days[&at(30, hour)].clone();
            let start = day.as_object_mut().unwrap().remove("start");
            day.as_object_mut().unwrap().remove("timeZone");
            let is_kept = own_day && own_hour.is_none();
            assert_eq!(
                start.is_some(),
                own_day || own_hour.is_some(),
                "{name}: {event}"
            );
            assert_eq!(start == Some(json!(at(30, 13))), is_kept, "{name}: {event}");
            assert_eq!(day, wanted, "{name}: {event}");
        }
    }
}

/// Changes the description of 2026-12-30 in an editor that names the day in UTC as `utc_id`.
///
/// The editor opens before another client changes the series by `theirs`. The result is the
/// occurrences on the server.
fn save_a_day_named_in_utc(zone: &str, utc_id: &str, theirs: &Value, is_online: bool) -> Value {
    let (fixture, id) = with_series(Some(zone), json!({"count": 9}), json!({}));
    let editor = occurrence_in_editor(&fixture, "Daily", zone, "20261230");
    let editor = with_utc_id(&editor, utc_id);
    let account = fixture.server.account_id();
    fixture
        .client
        .event_update(&account, &id, theirs.clone())
        .unwrap();
    fixture.upload_and_refresh();
    fixture.set_online(is_online);
    let edited = editor.replacen("SUMMARY:", "DESCRIPTION:Mine\r\nSUMMARY:", 1);
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    fixture.set_online(true);
    let title = theirs["title"].as_str().unwrap_or("Daily");
    on_server(&fixture, title)["recurrenceOverrides"].clone()
}

#[test]
fn a_day_named_in_utc_gets_no_old_value_of_its_series() {
    for (zone, utc_id) in [
        ("Europe/Berlin", "20261230T090000Z"),
        ("Pacific/Auckland", "20261229T210000Z"),
    ] {
        for is_online in [true, false] {
            let theirs = json!({"title": "Theirs", "color": "blue", "priority": 7});
            let days = save_a_day_named_in_utc(zone, utc_id, &theirs, is_online);
            let wanted = json!({"2026-12-30T10:00:00": {"description": "Mine"}});
            assert_eq!(days, wanted, "{zone} {is_online}");
        }
    }
}

/// In UTC, the day has the date of the day before.
#[test]
fn a_change_of_a_day_after_the_new_end_goes_to_no_other_day() {
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 2});
    let theirs = json!({"recurrenceRule": rule});
    for is_online in [true, false] {
        let (zone, utc_id) = ("Pacific/Auckland", "20261229T210000Z");
        let days = save_a_day_named_in_utc(zone, utc_id, &theirs, is_online);
        let wanted = json!({"2026-12-30T10:00:00": {"description": "Mine"}});
        assert_eq!(days, wanted, "{is_online}");
    }
}

/// In the new zone, a changed or deleted day gets the digits that an additional occurrence had in
/// the old zone. Both changes stay.
#[test]
fn a_day_with_the_old_digits_of_an_additional_occurrence_keeps_its_change() {
    for (own, new) in [
        (json!({"title": "Regular"}), 14),
        (json!({"title": "Regular"}), 22),
        (json!({"excluded": true}), 14),
    ] {
        for is_online in [true, false] {
            let name = format!("{own} {new} online={is_online}");
            // At 10:00 in Auckland on December 31, it is 22:00 in Berlin on December 30.
            let days = json!({
                "2026-12-30T22:00:00": {"title": "Own"},
                "2026-12-31T10:00:00": own,
            });
            let auckland = Some("Pacific/Auckland");
            let (fixture, _) = with_series(auckland, json!({"count": 9}), days);
            fixture.set_online(is_online);
            // At 22:00 the series stays at its instant, and so on the day before.
            let [start, day] = if new == 22 { [27, 30] } else { [28, 31] };
            let start = format!("202612{start}");
            let moved = from_day(&row(&fixture), "Europe/Berlin", &start, new);
            fixture.modify_all(&moved).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();
            let event = on_server(&fixture, "Daily");
            let days = event["recurrenceOverrides"].as_object().unwrap();
            assert_eq!(days.len(), 2, "{name}: {event}");
            let regular = format!("2026-12-{day}T{new}:00:00");
            assert_eq!(days[&regular], own, "{name}: {event}");
            let added = &days["2026-12-30T10:00:00"]["title"];
            assert_eq!(added, "Own", "{name}: {event}");
        }
    }
}

/// A calendar whose user is offline and changed 2026-12-30 in an editor that names it in UTC.
///
/// The result has the text of that editor, with the day in the zone of the series.
fn with_an_offline_day_in_utc(zone: &str, utc_id: &str) -> (Fixture, Id, String) {
    let (fixture, id) = with_series(Some(zone), json!({"count": 9}), json!({}));
    let editor = occurrence_in_editor(&fixture, "Daily", zone, "20261230");
    let editor = editor.replacen("SUMMARY:", "DESCRIPTION:One\r\nSUMMARY:", 1);
    fixture.set_online(false);
    let in_utc = with_utc_id(&editor, utc_id);
    fixture.save(&in_utc, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    (fixture, id, editor)
}

const DAY_IN_UTC: [(&str, &str); 3] = [
    ("Europe/Berlin", "20261230T090000Z"),
    ("Pacific/Auckland", "20261229T210000Z"),
    ("America/New_York", "20261230T150000Z"),
];

#[test]
fn a_day_that_is_first_named_in_utc_stays_one_day_offline() {
    for (zone, utc_id) in DAY_IN_UTC {
        let (fixture, _, editor) = with_an_offline_day_in_utc(zone, utc_id);
        let edited = editor.replacen("SUMMARY:", "PRIORITY:5\r\nSUMMARY:", 1);
        fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        let rows = fixture.backend.cached_components();
        let ids = rows.values().flat_map(|row| row.lines());
        let ids = ids.filter(|line| line.starts_with("RECURRENCE-ID"));
        let wanted = format!("RECURRENCE-ID:{utc_id}");
        assert_eq!(ids.collect::<Vec<_>>(), [wanted], "{zone}");

        fixture.set_online(true);
        let days = on_server(&fixture, "Daily")["recurrenceOverrides"].clone();
        let wanted = json!({"2026-12-30T10:00:00": {"description": "One", "priority": 5}});
        assert_eq!(days, wanted, "{zone}");
    }
}

#[test]
fn a_client_deletes_a_day_in_utc_by_its_local_time() {
    for (zone, utc_id) in DAY_IN_UTC {
        let (fixture, id, _) = with_an_offline_day_in_utc(zone, utc_id);
        fixture.remove_one(id.as_str(), Some("20261230T100000"));
        let rows = fixture.backend.cached_components();
        assert_eq!(rows.len(), 1, "{zone}: {rows:?}");

        fixture.set_online(true);
        let days = on_server(&fixture, "Daily")["recurrenceOverrides"].clone();
        let wanted = json!({"2026-12-30T10:00:00": {"excluded": true}});
        assert_eq!(days, wanted, "{zone}");
    }
}

/// A client names an hour with no zone. Its digits are those of another hour in UTC.
#[test]
fn a_change_of_an_hour_with_no_zone_goes_to_that_hour() {
    let first = json!({"description": "One"});
    for (zone, utc_id, hour) in [
        ("Europe/Berlin", "20261230T110000Z", 11),
        ("Europe/Berlin", "20261230T110000Z", 12),
        ("America/New_York", "20261230T170000Z", 17),
        ("America/New_York", "20261230T170000Z", 12),
        ("Etc/UTC", "20261230T120000Z", 12),
    ] {
        let name = format!("{zone} {hour}");
        let rule = json!({"frequency": "hourly", "count": 90});
        let (fixture, _) = with_series(Some(zone), rule, json!({}));
        let shown = row_of(&fixture, "Daily").replace("\r\n ", "");
        let of_hour = |hour: u32, id: &str, text: &str| {
            let shown = from_day(&shown, zone, "20261230", hour);
            let own = format!("RECURRENCE-ID:{id}\r\n{text}\r\nSUMMARY:");
            shown.replacen("SUMMARY:", &own, 1)
        };
        fixture.set_online(false);
        let text = of_hour(12, utc_id, "DESCRIPTION:One");
        fixture.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        let text = match hour {
            12 => "DESCRIPTION:One\r\nPRIORITY:5",
            _ => "PRIORITY:5",
        };
        let text = of_hour(hour, &format!("20261230T{hour}0000"), text);
        fixture.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();

        fixture.set_online(true);
        let days = on_server(&fixture, "Daily")["recurrenceOverrides"].clone();
        let mut wanted = json!({"2026-12-30T12:00:00": first});
        wanted[format!("2026-12-30T{hour}:00:00")]["priority"] = json!(5);
        assert_eq!(days, wanted, "{name}");
    }
}

/// A client names an hour with no zone, and then this or a different hour in UTC.
#[test]
fn an_hour_that_is_first_named_with_no_zone_keeps_its_own_changes() {
    for (zone, offset, hour) in [
        ("Europe/Berlin", 1, 12),
        ("Europe/Berlin", 1, 13),
        ("America/New_York", -5, 12),
        ("Asia/Tokyo", 9, 21),
        ("Etc/UTC", 0, 12),
    ] {
        let name = format!("{zone} {hour}");
        let rule = json!({"frequency": "hourly", "count": 90});
        let (fixture, _) = with_series(Some(zone), rule, json!({}));
        let shown = row_of(&fixture, "Daily").replace("\r\n ", "");
        let save = |hour: i32, id: &str, priority: i32| {
            let shown = from_day(&shown, zone, "20261230", hour.unsigned_abs());
            let own = format!("RECURRENCE-ID:{id}\r\nPRIORITY:{priority}\r\nSUMMARY:");
            let text = shown.replacen("SUMMARY:", &own, 1);
            fixture.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        };
        fixture.set_online(false);
        save(12, "20261230T120000", 1);
        save(hour, &format!("20261230T{:02}0000Z", hour - offset), 5);

        fixture.set_online(true);
        let days = on_server(&fixture, "Daily")["recurrenceOverrides"].clone();
        let mut wanted = json!({"2026-12-30T12:00:00": {"priority": 1}});
        wanted[format!("2026-12-30T{hour}:00:00")] = json!({"priority": 5});
        assert_eq!(days, wanted, "{name}");
    }
}

/// Offline, the calendar has one day of a series that it does not have.
#[test]
fn a_day_without_its_series_keeps_one_row_and_is_not_a_different_day() {
    let zone = "Europe/Berlin";
    let text = |id: &str, priority: u32| {
        let times = [
            time_line("DTSTART", zone, "20261230", 12),
            time_line("DTEND", zone, "20261230", 13),
        ];
        let [start, end] = times;
        format!(
            "BEGIN:VEVENT\r\nUID:one-day\r\nDTSTAMP:20261201T000000Z\r\n{start}{end}\
             RECURRENCE-ID{id}\r\nPRIORITY:{priority}\r\nSUMMARY:One day\r\nEND:VEVENT\r\n"
        )
    };
    let priorities = |fixture: &Fixture| {
        let rows = fixture.backend.cached_components().into_values();
        let lines = rows.flat_map(|row| row.lines().map(str::to_owned).collect::<Vec<_>>());
        let own = lines.filter(|line| line.starts_with("PRIORITY:"));
        own.collect::<Vec<_>>()
    };
    let with_day = || {
        let (fixture, _) = with_series(Some(zone), json!({"count": 5}), json!({}));
        fixture.set_online(false);
        fixture.save(&text(":20261230T110000Z", 1), None).unwrap();
        assert_eq!(priorities(&fixture), ["PRIORITY:1"]);
        fixture
    };

    let fixture = with_day();
    let same = text(&format!(";TZID={zone}:20261230T120000"), 5);
    fixture.save(&same, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    assert_eq!(priorities(&fixture), ["PRIORITY:5"], "the same day");

    // 11:00 with no zone is not 11:00 in UTC.
    let fixture = with_day();
    let other = text(":20261230T110000", 5);
    fixture.save(&other, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    let mut both = priorities(&fixture);
    both.sort();
    assert_eq!(both, ["PRIORITY:1", "PRIORITY:5"], "a different day");
}
