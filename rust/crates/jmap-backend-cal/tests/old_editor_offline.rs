// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The editor of an event stays open while the user changes the event offline in the calendar.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use std::ffi::CString;
use std::ptr;

use eds_sys::{
    E_CAL_OBJ_MOD_THIS, E_CAL_OBJ_MOD_THIS_AND_FUTURE, E_CAL_OPERATION_FLAG_NONE,
    e_cal_backend_sync_remove_objects, e_cal_component_get_as_string, e_cal_component_id_free,
    e_cal_component_id_new, e_util_free_nullable_object_slist,
};
use glib_sys::{g_slist_free, g_slist_prepend};
use jmap_backend_core::marshal::take_string;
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

const ZONE: &str = "Europe/Berlin";
const MONDAY: &str = "2026-12-28T10:00:00";
const TUESDAY: &str = "2026-12-29T10:00:00";
const WEDNESDAY: &str = "2026-12-30T10:00:00";
const FRIDAY: &str = "2027-01-01T10:00:00";

/// A daily series with a deleted Tuesday and a changed Wednesday.
fn with_series() -> (Fixture, Id) {
    let fixture = Fixture::start();
    let event = CalendarEvent::simple(fixture.calendar_id.clone(), "Daily", MONDAY, "PT1H");
    let mut event = serde_json::to_value(event).unwrap();
    event["uid"] = json!("daily-1");
    event["timeZone"] = json!(ZONE);
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 9});
    event["recurrenceOverrides"] =
        json!({TUESDAY: {"excluded": true}, WEDNESDAY: {"title": "Own"}});
    let id = fixture.create(&serde_json::from_value(event).unwrap());
    fixture.upload_and_refresh();
    (fixture, id)
}

/// The row of the series, without its occurrences.
fn series(fixture: &Fixture) -> String {
    let rows = fixture.backend.cached_components();
    let series = rows.into_values().find(|row| row.contains("RRULE"));
    series.expect("the calendar has the series")
}

fn excluded(fixture: &Fixture) -> Vec<String> {
    let overrides = fixture.overrides("daily-1").into_iter();
    let gone = overrides.filter(|(_, own)| own["excluded"] == json!(true));
    gone.map(|(day, _)| day).collect()
}

fn on_server(fixture: &Fixture) -> Value {
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    let (_, event) = account.calendar_events.iter().next().unwrap();
    serde_json::to_value(event).unwrap()
}

/// `text` with the line of `name` replaced by `line`.
fn with_line(text: &str, name: &str, line: &str) -> String {
    let is_line = |found: &&str| found.starts_with(name);
    let old = text.lines().find(is_line).expect(name);
    text.replacen(old, line, 1)
}

fn renamed(text: &str) -> String {
    with_line(text, "SUMMARY", "SUMMARY:Renamed")
}

/// `text` without its last deleted day.
fn without_last_exdate(text: &str) -> String {
    let last = text.lines().rfind(|line| line.starts_with("EXDATE"));
    text.replacen(&format!("{}\r\n", last.expect("a deleted day")), "", 1)
}

#[test]
fn a_deleted_day_stays_deleted() {
    let (fixture, id) = with_series();
    let opened = series(&fixture);
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some("20261228T100000"));
    fixture.modify_all(&renamed(&opened)).unwrap();
    assert_eq!(series(&fixture).matches("EXDATE").count(), 2);
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [MONDAY, TUESDAY]);
    assert_eq!(fixture.titles(), [("daily-1".into(), "Renamed".into())]);
}

#[test]
fn a_deleted_day_with_values_of_its_own_stays_deleted() {
    let (fixture, id) = with_series();
    let opened = series(&fixture);
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some("20261230T100000"));
    fixture.modify_all(&renamed(&opened)).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [TUESDAY, WEDNESDAY]);
}

#[test]
fn each_deleted_day_stays_deleted_after_two_saves() {
    let (fixture, id) = with_series();
    fixture.set_online(false);
    let opened = series(&fixture);
    fixture.remove_one(id.as_str(), Some("20261228T100000"));
    let opened_later = series(&fixture);
    fixture.remove_one(id.as_str(), Some("20270101T100000"));
    fixture.modify_all(&renamed(&opened_later)).unwrap();
    let place = opened.replacen("SUMMARY", "LOCATION:Room\r\nSUMMARY", 1);
    fixture.modify_all(&place).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [MONDAY, TUESDAY, FRIDAY]);
    assert_eq!(fixture.titles(), [("daily-1".into(), "Renamed".into())]);
}

/// The user opens the editor after the deletion, and takes the day out of the list there.
#[test]
fn a_day_that_the_user_brings_back_in_the_editor_returns() {
    let (fixture, id) = with_series();
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some("20261228T100000"));
    let opened = series(&fixture);
    fixture.modify_all(&without_last_exdate(&opened)).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [TUESDAY]);
}

#[test]
fn a_day_that_the_user_brings_back_in_an_old_editor_returns() {
    let (fixture, id) = with_series();
    let opened = series(&fixture);
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some("20261228T100000"));
    fixture.modify_all(&without_last_exdate(&opened)).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [MONDAY]);
}

#[test]
fn a_series_that_ends_earlier_keeps_its_end() {
    let (fixture, id) = with_series();
    let opened = series(&fixture);
    fixture.set_online(false);
    let rid = Some("20270101T100000");
    fixture.remove_scope(id.as_str(), rid, E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    let rule = |text: &str| {
        let rule = text.lines().find(|line| line.starts_with("RRULE"));
        rule.unwrap().rsplit(':').next().unwrap().to_owned()
    };
    let shorter = rule(&series(&fixture));
    assert_ne!(rule(&opened), shorter);
    fixture.modify_all(&renamed(&opened)).unwrap();
    assert_eq!(rule(&series(&fixture)), shorter);
    fixture.set_online(true);
    assert_eq!(on_server(&fixture)["recurrenceRule"]["count"], json!(4));
}

#[test]
fn a_different_field_keeps_its_offline_change() {
    let (fixture, _) = with_series();
    let opened = series(&fixture);
    fixture.set_online(false);
    fixture.modify_all(&renamed(&opened)).unwrap();
    let place = opened.replacen("SUMMARY", "LOCATION:Room\r\nSUMMARY", 1);
    fixture.modify_all(&place).unwrap();
    fixture.set_online(true);
    assert_eq!(fixture.titles(), [("daily-1".into(), "Renamed".into())]);
    assert!(on_server(&fixture).to_string().contains("Room"));
}

#[test]
fn the_last_save_of_one_field_wins() {
    let (fixture, _) = with_series();
    let opened = series(&fixture);
    fixture.set_online(false);
    fixture.modify_all(&renamed(&opened)).unwrap();
    let second = with_line(&opened, "SUMMARY", "SUMMARY:Second");
    fixture.modify_all(&second).unwrap();
    // This editor shows the last save, and the user sets the first title again.
    let first = with_line(&series(&fixture), "SUMMARY", "SUMMARY:Daily");
    fixture.modify_all(&first).unwrap();
    fixture.set_online(true);
    assert_eq!(fixture.titles(), [("daily-1".into(), "Daily".into())]);
}

#[test]
fn a_changed_occurrence_keeps_its_offline_change() {
    let (fixture, _) = with_series();
    let rows = fixture.backend.cached_components();
    let opened = rows
        .values()
        .find(|row| row.contains("SUMMARY:Own"))
        .unwrap();
    fixture.set_online(false);
    let save = |text: &str| fixture.save(text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    save(&renamed(opened));
    save(&opened.replacen("SUMMARY", "LOCATION:Room\r\nSUMMARY", 1));
    fixture.set_online(true);
    let own = &fixture.overrides("daily-1")[WEDNESDAY];
    assert_eq!(own["title"], "Renamed", "{own}");
    assert!(own.to_string().contains("Room"), "{own}");
}

/// Opens the editor of Thursday, which has no change of its own.
fn thursday(fixture: &Fixture) -> String {
    let row = series(fixture).replace("20261228T100000", "20261231T100000");
    let is_kept = |line: &&str| !line.starts_with("RRULE") && !line.starts_with("EXDATE");
    let lines: Vec<_> = row.lines().filter(is_kept).collect();
    let id = "RECURRENCE-ID;TZID=Europe/Berlin:20261231T100000";
    format!("{}\r\n", lines.join("\r\n")).replacen("SUMMARY", &format!("{id}\r\nSUMMARY"), 1)
}

const THURSDAY: &str = "2026-12-31T10:00:00";

fn in_a_room(text: &str) -> String {
    text.replacen("SUMMARY", "LOCATION:Room\r\nSUMMARY", 1)
}

#[test]
fn a_day_does_not_keep_the_old_title_of_the_series() {
    let (fixture, _) = with_series();
    let opened = thursday(&fixture);
    fixture.set_online(false);
    let edited = renamed(&series(&fixture));
    fixture.modify_all(&edited).unwrap();
    let edited = in_a_room(&opened);
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    let rows = fixture.backend.cached_components();
    let is_day = |row: &&String| row.contains("Room") && row.contains("SUMMARY:Renamed");
    assert!(rows.values().any(|row| is_day(&row)), "{rows:?}");
    fixture.set_online(true);
    let own = &fixture.overrides("daily-1")[THURSDAY];
    assert!(own.to_string().contains("Room"), "{own}");
    assert_eq!(own.get("title"), None, "{own}");
    assert_eq!(fixture.titles(), [("daily-1".into(), "Renamed".into())]);
}

#[test]
fn a_day_keeps_its_first_offline_change() {
    let (fixture, _) = with_series();
    let opened = thursday(&fixture);
    fixture.set_online(false);
    let moved = opened.replace(
        "DTSTART;TZID=Europe/Berlin:20261231T10",
        "DTSTART;TZID=Europe/Berlin:20261231T15",
    );
    assert_ne!(moved, opened);
    let save = |text: &str| fixture.save(text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    save(&moved);
    save(&renamed(&opened));
    fixture.set_online(true);
    let own = &fixture.overrides("daily-1")[THURSDAY];
    assert_eq!(own["title"], "Renamed", "{own}");
    assert_eq!(own["start"], "2026-12-31T15:00:00", "{own}");
}

#[test]
fn a_single_event_keeps_its_new_time() {
    let fixture = Fixture::start();
    let event = CalendarEvent::simple(fixture.calendar_id.clone(), "Lunch", MONDAY, "PT1H");
    fixture.create(&event);
    fixture.upload_and_refresh();
    let row = || fixture.backend.cached_components().into_values().next();
    let opened = row().unwrap();
    fixture.set_online(false);
    let moved = opened.replace("20261228T100000", "20261228T220000");
    assert_ne!(moved, opened);
    fixture.modify_all(&moved).unwrap();
    fixture.modify_all(&renamed(&opened)).unwrap();
    assert!(row().unwrap().contains("20261228T220000"));
    fixture.set_online(true);
    let event = on_server(&fixture);
    assert_eq!(event["title"], "Renamed");
    assert_eq!(event["start"], "2026-12-28T22:00:00");
}

#[test]
fn a_new_event_keeps_each_offline_change() {
    let fixture = Fixture::start();
    fixture.set_online(false);
    let event = "BEGIN:VEVENT\r\nUID:offline-1\r\nDTSTAMP:20261227T100000Z\r\nSUMMARY:Daily\r\n\
         DTSTART:20261228T100000Z\r\nDTEND:20261228T110000Z\r\n\
         RRULE:FREQ=DAILY;COUNT=5\r\nEND:VEVENT\r\n";
    fixture.save(event, None).unwrap();
    let opened = series(&fixture);
    fixture.remove_one("offline-1", Some("20261229T100000Z"));
    fixture.modify_all(&in_a_room(&opened)).unwrap();
    fixture.modify_all(&renamed(&opened)).unwrap();
    fixture.set_online(true);
    let event = on_server(&fixture);
    assert_eq!(event["title"], "Renamed");
    assert!(event.to_string().contains("Room"), "{event}");
    assert_eq!(
        event["recurrenceOverrides"][TUESDAY]["excluded"],
        json!(true)
    );
}

/// The upload ends while the editor is open, which shows the deletion.
#[test]
fn a_day_that_the_user_brings_back_after_the_upload_returns() {
    let (fixture, id) = with_series();
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some("20261228T100000"));
    let opened = series(&fixture);
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [MONDAY, TUESDAY]);
    fixture.modify_all(&without_last_exdate(&opened)).unwrap();
    assert_eq!(excluded(&fixture), [TUESDAY]);
}

/// Another client changes the event after the offline change.
#[test]
fn a_change_of_another_client_stays_too() {
    let (fixture, id) = with_series();
    let opened = series(&fixture);
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some("20261228T100000"));
    let account = fixture.server.account_id();
    let patch = json!({"description": "Agenda"});
    fixture.client.event_update(&account, &id, patch).unwrap();
    fixture.modify_all(&renamed(&opened)).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [MONDAY, TUESDAY]);
    let event = on_server(&fixture);
    assert_eq!(
        (&event["title"], &event["description"]),
        (&json!("Renamed"), &json!("Agenda"))
    );
}

/// Deletes one day, and gives the series that EDS then sends to the open calendar views.
fn remove_day(fixture: &Fixture, id: &Id, day: &str) -> String {
    let (uid, day) = (
        CString::new(id.as_str()).unwrap(),
        CString::new(day).unwrap(),
    );
    let (mut old, mut new, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: a live backend, a list of one live id and writable out-parameters.
    unsafe {
        let one = e_cal_component_id_new(uid.as_ptr(), day.as_ptr());
        let ids = g_slist_prepend(ptr::null_mut(), one.cast());
        e_cal_backend_sync_remove_objects(
            fixture.backend.raw.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ids,
            E_CAL_OBJ_MOD_THIS,
            E_CAL_OPERATION_FLAG_NONE,
            &mut old,
            &mut new,
            &mut error,
        );
        assert!(error.is_null());
        let text = take_string(e_cal_component_get_as_string((*new).data.cast()));
        e_util_free_nullable_object_slist(old);
        e_util_free_nullable_object_slist(new);
        g_slist_free(ids);
        e_cal_component_id_free(one.cast());
        text.unwrap()
    }
}

/// Evolution opens the editor with the text from the view, and not from the cache.
#[test]
fn a_day_returns_in_an_editor_that_shows_the_text_of_the_view() {
    let (fixture, id) = with_series();
    fixture.set_online(false);
    let opened = remove_day(&fixture, &id, "20261228T100000");
    fixture.modify_all(&without_last_exdate(&opened)).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [TUESDAY]);
}

/// The editor is open during an upload, and the user then deletes one more day offline.
#[test]
fn a_day_that_goes_after_an_upload_stays_deleted() {
    for is_saved_before in [false, true] {
        let (fixture, id) = with_series();
        let mut opened = series(&fixture);
        fixture.set_online(false);
        if is_saved_before {
            fixture.modify_all(&in_a_room(&opened)).unwrap();
            opened = series(&fixture);
        }
        fixture.remove_one(id.as_str(), Some("20261228T100000"));
        fixture.set_online(true);
        fixture.set_online(false);
        fixture.remove_one(id.as_str(), Some("20270101T100000"));
        fixture.modify_all(&renamed(&opened)).unwrap();
        assert_eq!(series(&fixture).matches("EXDATE").count(), 3);
        fixture.set_online(true);
        assert_eq!(excluded(&fixture), [MONDAY, TUESDAY, FRIDAY]);
        let event = on_server(&fixture);
        assert_eq!(event["title"], "Renamed");
        assert_eq!(event.to_string().contains("Room"), is_saved_before);
    }
}

/// Another client changes the event while the editor is open, and then the user does it offline.
#[test]
fn an_offline_change_after_one_of_another_client_stays() {
    let (fixture, id) = with_series();
    let opened = series(&fixture);
    let account = fixture.server.account_id();
    let patch = |patch| fixture.client.event_update(&account, &id, patch).unwrap();
    patch(json!({"description": "Agenda", "title": "Theirs"}));
    fixture.upload_and_refresh();
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some("20261228T100000"));
    patch(json!({"description": "New agenda"}));
    fixture.modify_all(&in_a_room(&opened)).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [MONDAY, TUESDAY]);
    let event = on_server(&fixture);
    assert_eq!(event["title"], "Theirs");
    assert_eq!(event["description"], "New agenda");
    assert!(event.to_string().contains("Room"), "{event}");
}

/// Opens the editor of Thursday, as a view shows it: with the rules of the series.
fn thursday_with_rules(fixture: &Fixture) -> String {
    let rules = series(fixture);
    let is_rule = |line: &&str| line.starts_with("RRULE") || line.starts_with("EXDATE");
    let rules = rules.lines().filter(is_rule);
    let rules: String = rules.map(|line| format!("{line}\r\n")).collect();
    thursday(fixture).replacen("SUMMARY", &format!("{rules}SUMMARY"), 1)
}

fn events_on_server(fixture: &Fixture) -> Vec<Value> {
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    let events = account.calendar_events.iter();
    events
        .map(|(_, event)| serde_json::to_value(event).unwrap())
        .collect()
}

/// The user deletes Friday, and then changes Thursday and all later days in the older editor.
#[test]
fn a_deleted_day_stays_deleted_in_the_later_part_of_a_split_series() {
    for is_opened_after_a_save in [false, true] {
        let (fixture, id) = with_series();
        let mut opened = thursday_with_rules(&fixture);
        fixture.set_online(false);
        if is_opened_after_a_save {
            fixture.modify_all(&in_a_room(&series(&fixture))).unwrap();
            opened = thursday_with_rules(&fixture);
        }
        fixture.remove_one(id.as_str(), Some("20270101T100000"));
        let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        fixture.save(&renamed(&opened), scope).unwrap();
        fixture.set_online(true);
        let events = events_on_server(&fixture);
        assert_eq!(events.len(), 2);
        let later = events.iter().find(|event| event["title"] == "Renamed");
        let later = later.unwrap();
        let friday = &later["recurrenceOverrides"][FRIDAY];
        assert_eq!(friday["excluded"], json!(true), "{later}");
        assert_eq!(later.to_string().contains("Room"), is_opened_after_a_save);
    }
}

/// From the first occurrence on, EDS replaces the series and does not split it.
#[test]
fn a_deleted_day_stays_deleted_after_a_change_from_the_first_day_on() {
    let (fixture, id) = with_series();
    let id_line = "RECURRENCE-ID;TZID=Europe/Berlin:20261228T100000\r\nSUMMARY";
    let opened = series(&fixture).replacen("SUMMARY", id_line, 1);
    fixture.set_online(false);
    fixture.modify_all(&in_a_room(&series(&fixture))).unwrap();
    fixture.remove_one(id.as_str(), Some("20270101T100000"));
    let scope = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    fixture.save(&renamed(&opened), scope).unwrap();
    fixture.set_online(true);
    assert_eq!(excluded(&fixture), [TUESDAY, FRIDAY]);
    let events = events_on_server(&fixture);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["title"], "Renamed");
    assert!(events[0].to_string().contains("Room"), "{events:?}");
}

/// Two editors of Thursday are open, and each one adds one of `entries`.
fn day_after_two_editors(entries: [&str; 2], online: bool) -> Value {
    let (fixture, _) = with_series();
    let opened = thursday(&fixture);
    fixture.set_online(online);
    for entry in entries {
        let edited = opened.replacen("END:VEVENT", &format!("{entry}\r\nEND:VEVENT"), 1);
        fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    }
    fixture.set_online(true);
    fixture.overrides("daily-1").remove(THURSDAY).unwrap()
}

#[test]
fn two_editors_each_add_a_category_to_a_day() {
    for online in [true, false] {
        let own = day_after_two_editors(["CATEGORIES:mine", "CATEGORIES:other"], online);
        let both = json!({"mine": true, "other": true});
        assert_eq!(own["keywords"], both, "online: {online}");
    }
}

#[test]
fn two_editors_each_add_a_reminder_to_a_day() {
    let alarm = |before: &str| {
        format!(
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Daily\r\n\
             TRIGGER;RELATED=START:-PT{before}M\r\nEND:VALARM"
        )
    };
    for online in [true, false] {
        let own = day_after_two_editors([&alarm("5"), &alarm("15")], online);
        let alerts = own["alerts"].as_object().map_or(0, |alerts| alerts.len());
        assert_eq!(alerts, 2, "online: {online}, {own}");
    }
}
