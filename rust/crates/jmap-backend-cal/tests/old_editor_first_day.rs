// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! "This and future" from a day at the start or at the end of a series, where EDS writes no
//! correct end.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use eds_sys::E_CAL_OBJ_MOD_THIS_AND_FUTURE;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use offline_upload::Refuse;
use serde_json::{Value, json};

/// A server that takes each change.
#[derive(Clone, Default)]
struct NoFault;

impl Refuse for NoFault {
    fn answer(&self, _body: &[u8]) -> Option<(u16, Vec<u8>)> {
        None
    }
}

type Fixture = offline_upload::Fixture<NoFault>;

const MONDAY: &str = "2026-12-28T10:00:00";

/// The members with the time of a series, and the time of its start as EDS names it.
fn shapes() -> [(Value, &'static str); 5] {
    let start = "20261228T100000";
    [
        (json!({"timeZone": "Europe/Berlin"}), start),
        (json!({"timeZone": "Etc/UTC"}), "20261228T100000Z"),
        (json!({"timeZone": "Etc/GMT-5"}), start),
        (json!({"timeZone": null}), start),
        (
            json!({"start": "2026-12-28T00:00:00", "duration": "P1D", "showWithoutTime": true, "timeZone": null}),
            "20261228",
        ),
    ]
}

/// A daily series of 9 days with the members `shape`.
fn with_series(shape: &Value) -> (Fixture, Id) {
    let fixture = Fixture::start();
    let event = CalendarEvent::simple(fixture.calendar_id.clone(), "Daily", MONDAY, "PT1H");
    let mut event = serde_json::to_value(event).unwrap();
    event["uid"] = json!("daily-1");
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 9});
    let members = shape.as_object().unwrap().clone();
    event.as_object_mut().unwrap().extend(members);
    let id = fixture.create(&serde_json::from_value(event).unwrap());
    fixture.upload_and_refresh();
    (fixture, id)
}

/// The row of the series `title`.
fn row(fixture: &Fixture, title: &str) -> String {
    let rows = fixture.backend.cached_components();
    let is_wanted = |row: &String| row.contains(&format!("SUMMARY:{title}"));
    rows.into_values().find(is_wanted).expect(title)
}

/// The first day of the series in an editor, with a new title.
fn edited_first_day(fixture: &Fixture) -> String {
    let row = row(fixture, "Daily");
    let start = row.lines().find(|line| line.starts_with("DTSTART"));
    let id = start.unwrap().replacen("DTSTART", "RECURRENCE-ID", 1);
    row.replacen("SUMMARY:Daily", &format!("{id}\r\nSUMMARY:Renamed"), 1)
}

fn on_server(fixture: &Fixture, title: &str) -> Value {
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    assert_eq!(account.calendar_events.iter().count(), 2);
    let mut events = account.calendar_events.iter();
    let event = events.find(|(_, event)| event.title.as_deref() == Some(title));
    serde_json::to_value(event.expect(title).1).unwrap()
}

/// Checks that the rule of the old series gives no day any more, in the calendar and on the server.
fn assert_old_series_ended(fixture: &Fixture, name: &str) {
    let row = row(fixture, "Daily");
    assert!(row.contains("UNTIL=2026122"), "{name}: {row}");
    assert!(!row.contains("COUNT="), "{name}: {row}");
    assert_eq!(row.matches("EXDATE").count(), 1, "{name}: {row}");
    let old = on_server(fixture, "Daily");
    let start = old["start"].as_str().unwrap();
    let rule = &old["recurrenceRule"];
    assert!(
        rule["until"].as_str().is_some_and(|until| until < start),
        "{name}: {old}"
    );
    assert_eq!(rule["count"], Value::Null, "{name}: {old}");
    assert_eq!(
        old["recurrenceOverrides"][start]["excluded"],
        json!(true),
        "{name}: {old}"
    );
    let new = on_server(fixture, "Renamed");
    assert_eq!(new["recurrenceRule"]["count"], json!(9), "{name}: {new}");
}

/// Saves the first day from the editor after `change`, for each wanted shape.
fn save_after(is_wanted: impl Fn(&Value) -> bool, change: impl Fn(&Fixture, &Id, &str)) {
    for (shape, first) in shapes().into_iter().filter(|(shape, _)| is_wanted(shape)) {
        for is_online in [true, false] {
            let name = format!("{shape} online={is_online}");
            let (fixture, id) = with_series(&shape);
            let edited = edited_first_day(&fixture);
            change(&fixture, &id, first);
            fixture.set_online(is_online);
            let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            fixture.save(&edited, scope).unwrap();
            if !is_online {
                let row = row(&fixture, "Daily");
                assert!(row.contains("UNTIL="), "{name}: {row}");
                fixture.set_online(true);
            }
            assert_old_series_ended(&fixture, &name);
        }
    }
}

#[test]
fn a_series_ends_if_its_first_day_was_deleted() {
    save_after(
        |_| true,
        |fixture, id, first| fixture.remove_one(id.as_str(), Some(first)),
    );
}

#[test]
fn a_series_ends_if_another_client_moved_it_to_a_later_day() {
    save_after(
        |_| true,
        |fixture, id, _| {
            let account = fixture.server.account_id();
            let event = &on_server_alone(fixture)["start"];
            let later = event.as_str().unwrap().replace("12-28", "12-30");
            let patch = json!({ "start": later });
            fixture.client.event_update(&account, id, patch).unwrap();
            fixture.upload_and_refresh();
        },
    );
}

/// The one event of the calendar.
fn on_server_alone(fixture: &Fixture) -> Value {
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    let (_, event) = account.calendar_events.iter().next().unwrap();
    serde_json::to_value(event).unwrap()
}

/// Adds an occurrence 8 days before the start.
fn add_earlier_day(fixture: &Fixture, id: &Id, mut overrides: Value) {
    let start = on_server_alone(fixture)["start"].clone();
    let day = start.as_str().unwrap().replace("12-28", "12-20");
    overrides[day] = json!({});
    let patch = json!({ "recurrenceOverrides": overrides });
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, id, patch).unwrap();
    fixture.upload_and_refresh();
}

/// No other change is necessary: the first regular day is not the first occurrence.
#[test]
fn a_series_with_an_additional_day_before_its_start_ends() {
    let with_time = |shape: &Value| shape.get("showWithoutTime").is_none();
    save_after(with_time, |fixture, id, _| {
        add_earlier_day(fixture, id, json!({}));
    });
}

/// EDS does not see an earlier date, so it replaces the series and does not split it.
#[test]
fn an_all_day_series_with_an_additional_day_keeps_its_changed_occurrence() {
    let [.., (shape, _)] = shapes();
    for is_online in [true, false] {
        let (fixture, id) = with_series(&shape);
        let own = "2026-12-30T00:00:00";
        add_earlier_day(&fixture, &id, json!({own: {"title": "Own"}}));
        let edited = edited_first_day(&fixture);
        fixture.set_online(is_online);
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&edited, scope).unwrap();
        fixture.set_online(true);
        let event = on_server_alone(&fixture);
        assert_eq!(event["title"], "Renamed", "{event}");
        assert_eq!(event["recurrenceRule"]["count"], json!(9), "{event}");
        let overrides = &event["recurrenceOverrides"];
        assert_eq!(overrides[own]["title"], "Own", "{event}");
        assert_eq!(overrides.as_object().unwrap().len(), 2, "{event}");
    }
}

/// Another client can start a series on a day that its rule does not give.
#[test]
fn a_series_ends_if_only_its_start_stays() {
    for (shape, _) in shapes() {
        for is_online in [true, false] {
            let name = format!("{shape} online={is_online}");
            let (fixture, id) = with_series(&shape);
            let tuesdays = json!({"@type": "RecurrenceRule", "frequency": "weekly", "count": 5,
                "byDay": [{"@type": "NDay", "day": "tu"}]});
            let account = fixture.server.account_id();
            let patch = json!({ "recurrenceRule": tuesdays });
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
            let edited = edited_first_day(&fixture).replace("20261228", "20261229");
            fixture.set_online(is_online);
            let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            fixture.save(&edited, scope).unwrap();
            let row = row(&fixture, "Daily");
            assert!(row.contains("UNTIL=2026122"), "{name}: {row}");
            assert!(!row.contains("EXDATE"), "{name}: {row}");
            fixture.set_online(true);
            let old = on_server(&fixture, "Daily");
            let until = old["recurrenceRule"]["until"].as_str();
            assert!(
                until.is_some_and(|until| until < "2026-12-29T10:00:00"),
                "{name}: {old}"
            );
            let new = on_server(&fixture, "Renamed");
            // The count of the server includes the start, so 4 Tuesdays are left.
            let rule = &new["recurrenceRule"];
            let last = rule["until"].as_str();
            let ends = last.is_some_and(|last| last.starts_with("2027-01-19"));
            assert!(ends || rule["count"] == json!(4), "{name}: {new}");
        }
    }
}

/// A server can end a series at the start of its last occurrence. EDS compares this end, in UTC,
/// with the local time of the occurrence.
#[test]
fn a_series_ends_before_its_last_day() {
    // EDS shows `Etc/GMT-5` as UTC, and thus not the last day of such a series.
    let is_shown = |shape: &Value| shape["timeZone"] != json!("Etc/GMT-5");
    for (shape, _) in shapes().into_iter().filter(|(shape, _)| is_shown(shape)) {
        for is_online in [true, false] {
            let name = format!("{shape} online={is_online}");
            let (fixture, id) = with_series(&shape);
            let start = on_server_alone(&fixture)["start"].clone();
            let last = start.as_str().unwrap().replace("12-28", "12-31");
            let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "until": last});
            let account = fixture.server.account_id();
            let patch = json!({ "recurrenceRule": rule });
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
            let edited = edited_first_day(&fixture).replace("20261228", "20261231");
            fixture.set_online(is_online);
            let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            fixture.save(&edited, scope).unwrap();
            let text = row(&fixture, "Daily");
            assert!(text.contains("UNTIL=202612"), "{name}: {text}");
            assert!(!text.contains("EXDATE"), "{name}: {text}");
            fixture.set_online(true);
            let old = on_server(&fixture, "Daily");
            let until = old["recurrenceRule"]["until"].as_str().unwrap();
            assert!(
                ("2026-12-30"..last.as_str()).contains(&until),
                "{name}: {old}"
            );
            let new = on_server(&fixture, "Renamed");
            assert_eq!(new["start"], json!(last), "{name}: {new}");
        }
    }
}
