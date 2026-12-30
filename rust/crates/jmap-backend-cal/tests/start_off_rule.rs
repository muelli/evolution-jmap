// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A series with a count that starts on a day that its rule does not give.
//!
//! The server counts the start (RFC 8984 section 4.3.3), but EDS does not.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_CAL_OBJ_MOD_THIS_AND_FUTURE, ICalComponent, ICalTime, e_cal_cache_resolve_timezone_cb,
    e_cal_recur_generate_instances_sync, i_cal_component_new_from_string,
    i_cal_time_as_ical_string, i_cal_time_new_from_string, i_cal_timezone_get_utc_timezone,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GTRUE, g_free, gboolean, gpointer};
use gobject_sys::g_object_unref;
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

/// The members with the time of a series that starts on a Monday.
fn shapes() -> [Value; 5] {
    [
        json!({"timeZone": "Europe/Berlin"}),
        json!({"timeZone": "Etc/UTC"}),
        json!({"timeZone": "Etc/GMT-5"}),
        json!({"timeZone": null}),
        json!({"start": "2026-12-28T00:00:00", "duration": "P1D", "showWithoutTime": true, "timeZone": null}),
    ]
}

/// A series with the members `shape` from Monday 2026-12-28, for each Tuesday.
fn with_series(shape: &Value, count: u32) -> (Fixture, Id) {
    let fixture = Fixture::start();
    let start = "2026-12-28T10:00:00";
    let event = CalendarEvent::simple(fixture.calendar_id.clone(), "Weekly", start, "PT1H");
    let mut event = serde_json::to_value(event).unwrap();
    event["uid"] = json!("weekly-1");
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly",
        "count": count, "byDay": [{"@type": "NDay", "day": "tu"}]});
    let members = shape.as_object().unwrap().clone();
    event.as_object_mut().unwrap().extend(members);
    let id = fixture.create(&serde_json::from_value(event).unwrap());
    fixture.upload_and_refresh();
    (fixture, id)
}

/// Adds the month and the day of an occurrence to the list in `data`.
unsafe extern "C" fn keep_day(
    _series: *mut ICalComponent,
    start: *mut ICalTime,
    _end: *mut ICalTime,
    data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) -> gboolean {
    // SAFETY: EDS gives a live time, and `data` is the list of `days`.
    unsafe {
        let text = i_cal_time_as_ical_string(start);
        let day = CStr::from_ptr(text).to_str().unwrap()[4..8].to_owned();
        (*data.cast::<Vec<String>>()).push(day);
        g_free(text.cast());
    }
    GTRUE
}

/// The days that EDS shows for the event `title`.
fn days(fixture: &Fixture, title: &str) -> Vec<String> {
    let text = CString::new(row(fixture, title)).unwrap();
    let mut days: Vec<String> = Vec::new();
    // SAFETY: valid strings, and `days` lives until the call returns. Each object is freed.
    unsafe {
        let series = i_cal_component_new_from_string(text.as_ptr());
        let from = i_cal_time_new_from_string(c"20261201T000000Z".as_ptr());
        let to = i_cal_time_new_from_string(c"20270601T000000Z".as_ptr());
        e_cal_recur_generate_instances_sync(
            series,
            from,
            to,
            Some(keep_day),
            (&raw mut days).cast(),
            Some(e_cal_cache_resolve_timezone_cb),
            fixture.backend.cache.cast(),
            i_cal_timezone_get_utc_timezone(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        g_object_unref(from.cast());
        g_object_unref(to.cast());
        g_object_unref(series.cast());
    }
    days
}

/// The row of the event `title`.
fn row(fixture: &Fixture, title: &str) -> String {
    let rows = fixture.backend.cached_components();
    let is_wanted = |row: &String| row.contains(&format!("SUMMARY:{title}"));
    rows.into_values().find(is_wanted).expect(title)
}

/// The event `title` on the server.
fn on_server(fixture: &Fixture, title: &str) -> Value {
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    let mut events = account.calendar_events.iter();
    let event = events.find(|(_, event)| event.title.as_deref() == Some(title));
    serde_json::to_value(event.expect(title).1).unwrap()
}

/// The occurrence on `day` in an editor, with a new title.
fn edited_day(fixture: &Fixture, day: &str) -> String {
    let row = row(fixture, "Weekly");
    let start = row.lines().find(|line| line.starts_with("DTSTART"));
    let id = start.unwrap().replacen("DTSTART", "RECURRENCE-ID", 1);
    row.replacen("SUMMARY:Weekly", &format!("{id}\r\nSUMMARY:Renamed"), 1)
        .replace("20261228", day)
}

/// Checks that the server has the start and the first Tuesday of the old series, and no more.
fn assert_two_days_left(fixture: &Fixture) {
    let event = on_server(fixture, "Weekly");
    let rule = &event["recurrenceRule"];
    let is_correct = match rule["until"].as_str() {
        Some(until) => {
            until > "2026-12-29T10" && until < "2027-01-05T10" || until == "2026-12-29T00:00:00"
        }
        None => rule["count"] == json!(2),
    };
    assert!(is_correct, "{event}");
}

#[test]
fn eds_shows_the_days_of_the_server() {
    for shape in shapes() {
        for (count, wanted) in [
            (1, vec!["1228"]),
            (2, vec!["1228", "1229"]),
            (4, vec!["1228", "1229", "0105", "0112"]),
        ] {
            let (fixture, _) = with_series(&shape, count);
            assert_eq!(days(&fixture, "Weekly"), wanted, "{shape} {count}");
        }
    }
}

/// An event with a file takes a different way to its row.
#[test]
fn eds_shows_the_days_of_a_series_with_a_file() {
    let (fixture, id) = with_series(&shapes()[0], 4);
    let account = fixture.server.account_id();
    let blob = fixture.client.upload_blob(&account, "text/plain", "text");
    let file = json!({"@type": "Link", "rel": "enclosure", "blobId": blob.unwrap().blob_id,
        "title": "a.txt", "contentType": "text/plain"});
    let patch = json!({"links": {"a": file}});
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.upload_and_refresh();
    assert!(row(&fixture, "Weekly").contains("ATTACH"));
    let wanted = ["1228", "1229", "0105", "0112"];
    assert_eq!(days(&fixture, "Weekly"), wanted);
}

#[test]
fn another_change_keeps_the_count_of_the_server() {
    for shape in shapes() {
        for is_online in [true, false] {
            let (fixture, _) = with_series(&shape, 4);
            let edited = row(&fixture, "Weekly").replacen("SUMMARY:Weekly", "SUMMARY:Renamed", 1);
            fixture.set_online(is_online);
            fixture.modify_all(&edited).unwrap();
            fixture.set_online(true);
            let event = on_server(&fixture, "Renamed");
            assert_eq!(event["recurrenceRule"]["count"], json!(4), "{event}");
            assert_eq!(event["recurrenceRule"]["until"], Value::Null, "{event}");
        }
    }
}

/// The user sees the start and 4 more days while the editor is open, and after the save.
#[test]
fn the_server_gets_each_day_of_a_new_series() {
    let new = "BEGIN:VEVENT\r\nUID:new-1\r\nDTSTAMP:20261201T000000Z\r\n\
        DTSTART;TZID=Europe/Berlin:20261228T100000\r\nDTEND;TZID=Europe/Berlin:20261228T110000\r\n\
        SUMMARY:New\r\nRRULE:FREQ=WEEKLY;COUNT=4;BYDAY=TU\r\nEND:VEVENT\r\n";
    for is_online in [true, false] {
        let fixture = Fixture::start();
        fixture.upload_and_refresh();
        fixture.set_online(is_online);
        fixture.save(new, None).unwrap();
        let wanted = ["1228", "1229", "0105", "0112", "0119"];
        assert_eq!(days(&fixture, "New"), wanted, "online={is_online}");
        fixture.set_online(true);
        let event = on_server(&fixture, "New");
        assert_eq!(event["recurrenceRule"]["count"], json!(5), "{event}");
        fixture.upload_and_refresh();
        assert_eq!(days(&fixture, "New"), wanted, "online={is_online}");
    }
}

#[test]
fn a_split_keeps_each_day_on_the_server() {
    for shape in shapes() {
        for is_online in [true, false] {
            let name = format!("{shape} online={is_online}");
            let (fixture, _) = with_series(&shape, 4);
            let edited = edited_day(&fixture, "20270105");
            fixture.set_online(is_online);
            let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            fixture.save(&edited, scope).unwrap();
            fixture.set_online(true);
            fixture.upload_and_refresh();
            assert_eq!(days(&fixture, "Weekly"), ["1228", "1229"], "{name}");
            assert_eq!(days(&fixture, "Renamed"), ["0105", "0112"], "{name}");
            assert_two_days_left(&fixture);
        }
    }
}

#[test]
fn a_deletion_of_all_later_days_keeps_each_earlier_day_on_the_server() {
    for shape in shapes() {
        for is_online in [true, false] {
            let name = format!("{shape} online={is_online}");
            let (fixture, id) = with_series(&shape, 4);
            let edited = edited_day(&fixture, "20270105");
            let rid = edited.lines().find(|line| line.starts_with("RECUR"));
            let rid = rid.unwrap().rsplit(':').next();
            fixture.set_online(is_online);
            fixture.remove_scope(id.as_str(), rid, E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            fixture.set_online(true);
            fixture.upload_and_refresh();
            assert_eq!(days(&fixture, "Weekly"), ["1228", "1229"], "{name}");
            assert_two_days_left(&fixture);
        }
    }
}
