// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The upload of an event deletion that the user made offline and that the server refuses.
//!
//! EDS stops the upload at an error that it does not know, and then asks for no
//! changes. One refused deletion must not stop the calendar.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use std::ffi::CString;
use std::ptr;
use std::sync::{Arc, Mutex};

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CAL_OBJ_MOD_ALL, E_OFFLINE_STATE_LOCALLY_DELETED, E_OFFLINE_STATE_SYNCED,
    E_OFFLINE_STATE_UNKNOWN, ECalBackendSync, e_cal_backend_sync_remove_objects,
    e_cal_cache_remove_component, e_cal_component_id_free, e_cal_component_id_new,
    e_util_free_nullable_object_slist,
};
use glib_sys::{GError, GSList, GTRUE, g_error_free, g_slist_free, g_slist_prepend, gchar};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use offline_upload::Refuse;
use serde_json::{Value, json};

/// The answer of the server to a destroy of one event.
#[derive(Clone, Default)]
struct Refusal(Arc<Mutex<Refused>>);

#[derive(Default)]
struct Refused {
    /// The event, and the type of the `SetError`.
    event: Option<(String, &'static str)>,
    /// Whether each `CalendarEvent/get` after the refusal fails, until `allow_reads`.
    then_fail_reads: bool,
    reads_fail: bool,
}

impl Refusal {
    fn refuse(&self, id: &Id, error_type: &'static str) {
        self.0.lock().unwrap().event = Some((id.to_string(), error_type));
    }

    fn then_fail_reads(&self) {
        self.0.lock().unwrap().then_fail_reads = true;
    }
}

impl Refuse for Refusal {
    fn answer(&self, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        let request: Value = serde_json::from_slice(body).ok()?;
        let call = &request["methodCalls"][0];
        let mut refused = self.0.lock().unwrap();
        if refused.reads_fail && call[0] == "CalendarEvent/get" {
            refused.reads_fail = false;
            return Some((500, Vec::new()));
        }
        let (id, error_type) = refused.event.clone()?;
        let destroys = call[1]["destroy"].as_array()?;
        if call[0] != "CalendarEvent/set" || !destroys.contains(&json!(id)) {
            return None;
        }
        refused.reads_fail = refused.then_fail_reads;
        let error = json!({ "type": error_type, "description": "the event is \u{202e}locked" });
        let answer = json!({
            "methodResponses": [["CalendarEvent/set", {
                "accountId": call[1]["accountId"],
                "newState": "1",
                "notDestroyed": { id: error },
            }, call[2]]],
            "sessionState": "1",
        });
        Some((200, serde_json::to_vec(&answer).ok()?))
    }
}

type Fixture = offline_upload::Fixture<Refusal>;

/// Deletes an event as EDS does it for the user with no connection.
fn delete_offline(fixture: &Fixture, id: &Id) {
    delete_row_offline(fixture, id, ptr::null());
    assert_eq!(fixture.offline_state(id), E_OFFLINE_STATE_LOCALLY_DELETED);
}

fn delete_row_offline(fixture: &Fixture, id: &Id, rid: *const gchar) {
    let uid = CString::new(id.as_str()).unwrap();
    // SAFETY: a live cache, a NUL-terminated string and a valid or NULL `rid`.
    let ok = unsafe {
        e_cal_cache_remove_component(
            fixture.backend.cache,
            uid.as_ptr(),
            rid,
            0,
            E_CACHE_IS_OFFLINE,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(ok, GTRUE);
}

/// Deletes the standup and the lunch offline and adds the review on the server. The server refuses the destroy of the standup.
fn refused_with_other_changes(error_type: &'static str) -> (Fixture, [Id; 3]) {
    let fixture = Fixture::start();
    let standup = fixture.add_event("Standup");
    let lunch = fixture.add_event("Lunch");
    fixture.upload_and_refresh();
    delete_offline(&fixture, &standup);
    delete_offline(&fixture, &lunch);
    let review = fixture.add_event("Review");
    fixture.refusal.refuse(&standup, error_type);
    (fixture, [standup, lunch, review])
}

fn assert_standup_is_back(fixture: &Fixture, [standup, lunch, review]: &[Id; 3]) {
    let ical = fixture.backend.try_cached_component_ical(standup.as_str());
    assert!(
        ical.is_some_and(|ical| ical.contains("Standup")),
        "the refused event did not come back"
    );
    assert_eq!(fixture.offline_state(standup), E_OFFLINE_STATE_SYNCED);
    assert!(
        !fixture.is_on_the_server(lunch),
        "the lunch was not uploaded"
    );
    assert_eq!(fixture.offline_state(lunch), E_OFFLINE_STATE_UNKNOWN);
    assert!(
        fixture
            .backend
            .try_cached_component_ical(review.as_str())
            .is_some(),
        "the refresh did not bring the review"
    );
    assert_eq!(
        fixture.notices(),
        ["The server did not delete the event “Standup”: the event is locked"]
    );
}

#[test]
fn a_refused_offline_delete_brings_the_event_back_and_does_not_stop_the_other_changes() {
    let (fixture, ids) = refused_with_other_changes("forbidden");

    fixture.upload_and_refresh();
    assert_standup_is_back(&fixture, &ids);

    // The deletion does not wait any more: the user gets no second notice.
    fixture.upload_and_refresh();
    assert_standup_is_back(&fixture, &ids);
}

#[test]
fn a_refused_offline_delete_with_a_failed_read_after_it_brings_the_event_back() {
    let (fixture, ids) = refused_with_other_changes("forbidden");
    fixture.refusal.then_fail_reads();

    fixture.upload_and_refresh();

    assert_standup_is_back(&fixture, &ids);
}

#[test]
fn an_offline_delete_that_the_server_can_take_later_stays_pending() {
    let (fixture, [standup, ..]) = refused_with_other_changes("rateLimit");

    fixture.upload_and_refresh();

    assert_eq!(
        fixture.offline_state(&standup),
        E_OFFLINE_STATE_LOCALLY_DELETED
    );
    // EDS itself reports the refresh that failed.
    assert_eq!(
        fixture.notices(),
        ["set error: rateLimit (the event is locked)"]
    );
}

#[test]
fn a_refused_online_delete_gives_the_error_to_the_client() {
    let fixture = Fixture::start();
    let standup = fixture.add_event("Standup");
    fixture.upload_and_refresh();
    fixture.refusal.refuse(&standup, "forbidden");

    let uid = CString::new(standup.as_str()).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live backend, a list of one live id and writable out-parameters. Each
    // object that the calls give is freed one time.
    unsafe {
        let id = e_cal_component_id_new(uid.as_ptr(), ptr::null());
        let ids = g_slist_prepend(ptr::null_mut(), id.cast());
        let mut old: *mut GSList = ptr::null_mut();
        let mut new: *mut GSList = ptr::null_mut();
        e_cal_backend_sync_remove_objects(
            fixture.backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            ids,
            E_CAL_OBJ_MOD_ALL,
            0,
            &mut old,
            &mut new,
            &mut error,
        );
        e_util_free_nullable_object_slist(old);
        e_util_free_nullable_object_slist(new);
        g_slist_free(ids);
        e_cal_component_id_free(id.cast());
        assert!(!error.is_null(), "the client was not told of the refusal");
        g_error_free(error);
    }

    assert_eq!(fixture.offline_state(&standup), E_OFFLINE_STATE_SYNCED);
    assert_eq!(fixture.notices(), [""; 0]);
}

#[test]
fn a_refused_offline_delete_of_a_series_brings_its_changed_occurrence_back() {
    let fixture = Fixture::start();
    let mut event = CalendarEvent::simple(
        fixture.calendar_id.clone(),
        "Standup",
        "2026-12-28T10:00:00",
        "PT1H",
    )
    .with_recurrence_rule(
        serde_json::from_value(json!({ "frequency": "daily", "count": 5 })).unwrap(),
    );
    event.recurrence_overrides = Some(
        [(
            "2026-12-29T10:00:00".to_owned(),
            json!({ "title": "Long standup" }),
        )]
        .into(),
    );
    let series = fixture.create(&event);
    fixture.upload_and_refresh();
    let before = fixture.cached_without_stamps();
    assert_eq!(before.len(), 2, "{before:?}");
    let rid = before
        .keys()
        .filter_map(|key| key.split_once(' '))
        .find_map(|(_, rid)| (!rid.is_empty()).then(|| CString::new(rid).unwrap()))
        .expect("a row with a recurrence id");
    delete_offline(&fixture, &series);
    delete_row_offline(&fixture, &series, rid.as_ptr());
    assert!(fixture.backend.cached_components().is_empty());
    fixture.refusal.refuse(&series, "forbidden");

    fixture.upload_and_refresh();

    assert_eq!(fixture.cached_without_stamps(), before);
    assert_eq!(
        fixture.notices(),
        ["The server did not delete the event “Standup”: the event is locked"]
    );
}

/// The notice after the server refused the offline deletion of an event with this title.
fn notice_for_the_title(title: &str) -> (Id, Vec<String>) {
    let fixture = Fixture::start();
    let event = fixture.add_event(title);
    fixture.upload_and_refresh();
    delete_offline(&fixture, &event);
    fixture.refusal.refuse(&event, "forbidden");
    fixture.upload_and_refresh();
    (event, fixture.notices())
}

#[test]
fn an_event_title_cannot_turn_the_text_of_the_notice_around() {
    let (_, notices) = notice_for_the_title("Stand\u{202e}up");
    assert_eq!(
        notices,
        ["The server did not delete the event “Standup”: the event is locked"]
    );
}

#[test]
fn the_notice_names_an_event_with_an_invisible_title_by_its_id() {
    let (id, notices) = notice_for_the_title("\u{200b}");
    assert_eq!(
        notices,
        [format!(
            "The server did not delete the event “{id}”: the event is locked"
        )]
    );
}
