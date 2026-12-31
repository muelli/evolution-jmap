// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user drags a whole series to another time of the day.
//!
//! Evolution then changes the start and the end of the event. It keeps the rule as it was.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eds_sys::{E_CAL_OBJ_MOD_THIS, E_CAL_OBJ_MOD_THIS_AND_FUTURE};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use offline_upload::Refuse;
use serde_json::{Value, json};

/// A server that takes each change. If the value is true, the answer of an update gets lost.
#[derive(Clone, Default)]
struct LostUpdates(Arc<AtomicBool>);

impl Refuse for LostUpdates {
    fn answer(&self, _body: &[u8]) -> Option<(u16, Vec<u8>)> {
        None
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
