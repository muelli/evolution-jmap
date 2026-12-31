// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The upload of an event that the user saved offline and that the server refuses.
//!
//! EDS stops the upload at an error that it does not know, and then asks for no
//! changes. A refused save must not stop the calendar: the edit of the user
//! stays, and waits.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use std::ffi::CString;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_IS_ONLINE, E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS,
    E_CONFLICT_RESOLUTION_KEEP_LOCAL, E_OFFLINE_STATE_LOCALLY_CREATED,
    E_OFFLINE_STATE_LOCALLY_DELETED, E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED,
    E_OFFLINE_STATE_UNKNOWN, ECacheOfflineFlag, ECalBackendSync, ECalObjModType,
    e_cache_clear_offline_changes, e_cal_backend_sync_modify_objects,
    e_cal_backend_sync_remove_objects, e_cal_cache_get_component_extra, e_cal_cache_put_component,
    e_cal_cache_remove_component, e_cal_component_id_free, e_cal_component_id_new,
    e_cal_component_new_from_string, e_cal_meta_backend_save_component_sync,
    e_cal_meta_backend_set_sync_tag, e_util_free_nullable_object_slist,
};
use glib_sys::{
    GError, GSList, GTRUE, g_error_free, g_free, g_slist_free, g_slist_free_full, g_slist_prepend,
    gchar,
};
use gobject_sys::{g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::refused_uploads::{self, ClientSave, Pending};
use jmap_backend_core::subclass::register_static;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use offline_upload::Refuse;
use serde_json::{Value, json};

/// The server refuses each event with this text.
const BAD: &str = "badword";

/// The answer of the server to a create or an update with the text `BAD`.
#[derive(Clone, Default)]
struct Refusal(Arc<Mutex<Refused>>);

#[derive(Default)]
struct Refused {
    /// The type and the description of the `SetError`.
    error: Option<(&'static str, &'static str)>,
    /// How often the server gave the error.
    answers: usize,
    /// Whether the server gives HTTP 503 in place of the `SetError`.
    unavailable: bool,
    /// Whether the server refuses each deletion.
    deletes: bool,
    /// Whether the server makes a new event, but its answer does not arrive.
    lose_create_answers: bool,
    /// Whether each `CalendarEvent/get` gets an answer about no event.
    unusable_reads: bool,
    /// Whether the server gives HTTP 503 to each request.
    down: bool,
    /// Whether the server gives HTTP 503 to each request for changes.
    no_changes: bool,
    /// The method error for each search by uid.
    search_error: Option<&'static str>,
    /// The HTTP status of each search by uid.
    search_status: Option<u16>,
    /// How long each create takes to reach the server.
    create_delay: Duration,
    /// How long each update takes to reach the server.
    update_delay: Duration,
    /// The `sendSchedulingMessages` of each deletion.
    deletions: Vec<Value>,
}

impl Refusal {
    fn refuse(&self, error_type: &'static str, description: &'static str) {
        self.0.lock().unwrap().error = Some((error_type, description));
    }

    fn accept(&self) {
        self.0.lock().unwrap().error = None;
    }

    fn be_unavailable(&self) {
        self.0.lock().unwrap().unavailable = true;
    }

    fn lose_create_answers(&self, on: bool) {
        self.0.lock().unwrap().lose_create_answers = on;
    }

    fn be_down(&self, on: bool) {
        self.0.lock().unwrap().down = on;
    }

    fn refuse_deletes(&self) {
        self.0.lock().unwrap().deletes = true;
    }

    fn answers(&self) -> usize {
        self.0.lock().unwrap().answers
    }
}

impl Refuse for Refusal {
    fn answer(&self, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        let request: Value = serde_json::from_slice(body).ok()?;
        let call = &request["methodCalls"][0];
        if call[1]["create"].is_object() {
            let delay = self.0.lock().unwrap().create_delay;
            thread::sleep(delay);
        }
        if call[1]["update"].is_object() {
            let delay = self.0.lock().unwrap().update_delay;
            thread::sleep(delay);
        }
        let mut refused = self.0.lock().unwrap();
        if refused.down || (refused.no_changes && call[0] == "CalendarEvent/changes") {
            return Some((503, Vec::new()));
        }
        if call[0] == "CalendarEvent/query" && call[1]["filter"].to_string().contains("\"uid\"") {
            if let Some(status) = refused.search_status {
                return Some((status, Vec::new()));
            }
            if let Some(error) = refused.search_error {
                let answer = json!({
                    "methodResponses": [["error", { "type": error }, call[2]]],
                    "sessionState": "1",
                });
                return Some((200, serde_json::to_vec(&answer).ok()?));
            }
        }
        if call[1]["destroy"].is_array() {
            let tells_guests = call[1]["sendSchedulingMessages"].clone();
            refused.deletions.push(tells_guests);
        }
        if call[0] == "CalendarEvent/get" && refused.unusable_reads {
            let answer = json!({
                "methodResponses": [["CalendarEvent/get", {
                    "accountId": call[1]["accountId"],
                    "state": "1",
                    "list": [],
                    "notFound": [],
                }, call[2]]],
                "sessionState": "1",
            });
            return Some((200, serde_json::to_vec(&answer).ok()?));
        }
        let (error_type, description) = refused.error?;
        if call[0] != "CalendarEvent/set" {
            return None;
        }
        let destroyed = call[1]["destroy"][0].as_str().filter(|_| refused.deletes);
        let (kind, key) = if let Some(id) = destroyed {
            ("notDestroyed", id)
        } else {
            let (kind, objects) = [("notCreated", "create"), ("notUpdated", "update")]
                .into_iter()
                .find_map(|(kind, name)| Some((kind, call[1][name].as_object()?)))?;
            let (key, _) = objects
                .iter()
                .find(|(_, object)| object.to_string().contains(BAD))?;
            (kind, key.as_str())
        };
        refused.answers += 1;
        if refused.unavailable {
            return Some((503, Vec::new()));
        }
        let error = json!({ "type": error_type, "description": description });
        let answer = json!({
            "methodResponses": [["CalendarEvent/set", {
                "accountId": call[1]["accountId"],
                "newState": "1",
                kind: { key: error },
            }, call[2]]],
            "sessionState": "1",
        });
        Some((200, serde_json::to_vec(&answer).ok()?))
    }

    /// Takes the events out of each `/get` that is in the request of a write.
    fn spoil(&self, body: &mut Vec<u8>) {
        if !self.0.lock().unwrap().unusable_reads {
            return;
        }
        let Ok(mut answer) = serde_json::from_slice::<Value>(body) else {
            return;
        };
        for call in answer["methodResponses"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if call[0] == "CalendarEvent/get" {
                call[1]["list"] = json!([]);
            }
        }
        *body = serde_json::to_vec(&answer).unwrap();
    }

    fn loses_the_answer(&self, body: &[u8]) -> bool {
        self.0.lock().unwrap().lose_create_answers
            && serde_json::from_slice::<Value>(body)
                .is_ok_and(|body| body["methodCalls"][0][1]["create"].is_object())
    }
}

type Fixture = offline_upload::Fixture<Refusal>;

impl Fixture {
    /// The JSON text of each event on the server.
    fn events_on_the_server(&self) -> Vec<String> {
        self.client
            .events(&self.server.account_id())
            .expect("the server answers")
            .iter()
            .map(|event| serde_json::to_string(event).unwrap())
            .collect()
    }

    /// Whether one event on the server has all of `texts`.
    fn server_has(&self, texts: &[&str]) -> bool {
        self.events_on_the_server()
            .iter()
            .any(|event| texts.iter().all(|text| event.contains(text)))
    }

    fn extra(&self, uid: &str) -> Option<String> {
        let uid = CString::new(uid).unwrap();
        let mut extra: *mut gchar = ptr::null_mut();
        // SAFETY: a live cache, a NUL-terminated string and an out-parameter that is freed here.
        unsafe {
            e_cal_cache_get_component_extra(
                self.backend.cache,
                uid.as_ptr(),
                ptr::null(),
                &mut extra,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let text = read_string(extra);
            g_free(extra.cast());
            text
        }
    }

    /// Saves `ical` as EDS does it for the user with no connection.
    fn save_offline(&self, ical: &str, extra: Option<&str>) {
        self.put(ical, extra, E_CACHE_IS_OFFLINE);
    }

    /// Stores `ical` as EDS does it with a server copy.
    fn save_online(&self, ical: &str) {
        self.put(ical, None, E_CACHE_IS_ONLINE);
    }

    fn put(&self, ical: &str, extra: Option<&str>, flag: ECacheOfflineFlag) {
        let ical = CString::new(ical).unwrap();
        let extra = extra.map(|extra| CString::new(extra).unwrap());
        // SAFETY: a live cache, a component that this function owns, and a string or NULL.
        let ok = unsafe {
            let component = e_cal_component_new_from_string(ical.as_ptr());
            assert!(!component.is_null(), "not a component: {ical:?}");
            let ok = e_cal_cache_put_component(
                self.backend.cache,
                component,
                extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr()),
                0,
                flag,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            g_object_unref(component.cast());
            ok
        };
        assert_eq!(ok, GTRUE);
    }

    fn cached(&self, uid: &str) -> String {
        self.backend
            .try_cached_component_ical(uid)
            .unwrap_or_default()
    }

    fn edit_offline(&self, id: &Id, line: &str) {
        let uid = id.as_str();
        self.save_offline(
            &with_line(&self.cached(uid), line),
            self.extra(uid).as_deref(),
        );
        assert_eq!(self.offline_state(id), E_OFFLINE_STATE_LOCALLY_MODIFIED);
    }

    fn delete_offline(&self, id: &Id) {
        let uid = CString::new(id.as_str()).unwrap();
        // SAFETY: a live cache and a NUL-terminated string.
        let ok = unsafe {
            e_cal_cache_remove_component(
                self.backend.cache,
                uid.as_ptr(),
                ptr::null(),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(ok, GTRUE);
        assert_eq!(self.offline_state(id), E_OFFLINE_STATE_LOCALLY_DELETED);
    }

    /// Adds an event offline that the server refuses, and gives its local uid.
    fn create_offline(&self) -> Id {
        self.save_offline(
            &format!(
                "BEGIN:VEVENT\r\nUID:local-1\r\nDTSTAMP:20261201T000000Z\r\n\
                 DTSTART:20261230T100000Z\r\nDTEND:20261230T110000Z\r\n\
                 SUMMARY:Dinner\r\nDESCRIPTION:{BAD}\r\nEND:VEVENT\r\n"
            ),
            None,
        );
        let dinner = Id::new("local-1");
        assert_eq!(self.offline_state(&dinner), E_OFFLINE_STATE_LOCALLY_CREATED);
        dinner
    }

    /// Notes a refused upload of `id`, as an upload does it that stops at a later event.
    fn note_a_refusal(&self, id: &Id, pending: Pending) {
        // SAFETY: a live cache.
        let is_new = unsafe {
            refused_uploads::note(self.backend.cache.cast(), id.as_str(), pending, "locked")
        };
        assert_eq!(is_new, Some(true));
    }

    /// Makes the next refresh list the whole calendar.
    fn forget_the_sync_tag(&self) {
        // SAFETY: a live backend; NULL removes the tag.
        unsafe { e_cal_meta_backend_set_sync_tag(self.backend.raw, ptr::null()) };
    }

    /// Saves `ical` as a client does it with a connection.
    fn modify(&self, ical: &str, scope: ECalObjModType) -> Result<(), String> {
        let ical = CString::new(ical).unwrap();
        // SAFETY: a live backend, a list of one live string and writable out-parameters.
        // Each object that the call gives is freed one time.
        unsafe {
            let objects = g_slist_prepend(ptr::null_mut(), ical.as_ptr().cast_mut().cast());
            let mut old: *mut GSList = ptr::null_mut();
            let mut new: *mut GSList = ptr::null_mut();
            let mut error: *mut GError = ptr::null_mut();
            e_cal_backend_sync_modify_objects(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                objects,
                scope,
                0,
                &mut old,
                &mut new,
                &mut error,
            );
            e_util_free_nullable_object_slist(old);
            e_util_free_nullable_object_slist(new);
            g_slist_free(objects);
            result(error)
        }
    }

    /// Receives `ical` as a client does it for an import.
    fn receive(&self, ical: &str) -> Result<(), String> {
        let ical = CString::new(format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:PUBLISH\r\n{ical}END:VCALENDAR\r\n"
        ))
        .unwrap();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend, a live string and a writable out-parameter.
        unsafe {
            let class = g_type_class_peek(register_static::<JmapCalBackend>());
            let class = &(*class.cast::<JmapCalBackendClass>())
                .parent_class
                .parent_class;
            class.receive_objects_sync.unwrap()(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                ical.as_ptr(),
                0,
                &mut error,
            );
            result(error)
        }
    }

    /// Deletes one occurrence as a client does it with a connection.
    fn remove_occurrence(&self, id: &Id, rid: &str) -> Result<(), String> {
        let uid = CString::new(id.as_str()).unwrap();
        let rid = CString::new(rid).unwrap();
        // SAFETY: as `modify`, with a list of one live id.
        unsafe {
            let id = e_cal_component_id_new(uid.as_ptr(), rid.as_ptr());
            let ids = g_slist_prepend(ptr::null_mut(), id.cast());
            let mut old: *mut GSList = ptr::null_mut();
            let mut new: *mut GSList = ptr::null_mut();
            let mut error: *mut GError = ptr::null_mut();
            e_cal_backend_sync_remove_objects(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                ids,
                E_CAL_OBJ_MOD_THIS,
                0,
                &mut old,
                &mut new,
                &mut error,
            );
            e_util_free_nullable_object_slist(old);
            e_util_free_nullable_object_slist(new);
            g_slist_free(ids);
            e_cal_component_id_free(id.cast());
            result(error)
        }
    }

    /// Adds a series on the server and gives its id.
    fn add_series(&self) -> Id {
        self.create(
            &CalendarEvent::simple(
                self.calendar_id.clone(),
                "Gym",
                "2026-12-28T10:00:00",
                "PT1H",
            )
            .with_recurrence_rule(
                serde_json::from_value(json!({ "frequency": "daily", "count": 5 })).unwrap(),
            ),
        )
    }

    /// Changes the second occurrence of a series offline. EDS writes the series, then the occurrence.
    fn edit_occurrence_offline(&self, series: &Id, line: &str) {
        let uid = series.as_str();
        let (master, extra) = (self.cached(uid), self.extra(uid));
        let occurrence = with_line(&master, line)
            .replace("20261228T", "20261229T")
            .lines()
            .filter(|line| !line.starts_with("RRULE"))
            .collect::<Vec<_>>()
            .join("\r\n");
        let occurrence = with_line(&occurrence, "RECURRENCE-ID:20261229T100000Z");
        self.save_offline(&master, extra.as_deref());
        self.save_offline(&occurrence, extra.as_deref());
    }
}

/// # Safety
///
/// `error` must be NULL or an error that the caller owns.
unsafe fn result(error: *mut GError) -> Result<(), String> {
    if error.is_null() {
        return Ok(());
    }
    // SAFETY: the contract of this function.
    unsafe {
        let message = read_string((*error).message).unwrap_or_default();
        g_error_free(error);
        Err(message)
    }
}

/// `ical` with one more line at the end of the event.
fn with_line(ical: &str, line: &str) -> String {
    ical.replace("END:VEVENT", &format!("{line}\r\nEND:VEVENT"))
}

fn notice_of(title: &str, reason: &str) -> String {
    format!(
        "The server did not accept the event “{title}”, so your change is only on this computer: {reason}"
    )
}

/// The reason that the user sees for one day of a series that is not in the calendar.
const NO_SERIES: &str = "This is one day of a repeating event that is not in this calendar. \
     One day alone cannot be saved. Add the complete repeating event instead.";

fn notice_of_the_standup() -> String {
    notice_of("Standup", "the word is not permitted")
}

/// Edits the standup and the lunch offline and adds the review on the server. The server refuses the edit of the standup.
fn refused_with_other_changes() -> (Fixture, [Id; 3]) {
    let fixture = Fixture::start();
    let standup = fixture.add_event("Standup");
    let lunch = fixture.add_event("Lunch");
    fixture.upload_and_refresh();
    fixture.edit_offline(&standup, &format!("DESCRIPTION:{BAD}"));
    fixture.edit_offline(&lunch, "DESCRIPTION:goodword");
    let review = fixture.add_event("Review");
    fixture
        .refusal
        .refuse("invalidProperties", "the word is \u{202e}not permitted");
    (fixture, [standup, lunch, review])
}

fn assert_the_edit_waits(fixture: &Fixture, standup: &Id) {
    assert!(
        fixture.cached(standup.as_str()).contains(BAD),
        "the edit of the user is lost"
    );
    assert_eq!(
        fixture.offline_state(standup),
        E_OFFLINE_STATE_LOCALLY_MODIFIED
    );
    assert!(!fixture.server_has(&[BAD]));
}

/// The upload lands, but the request for the changes after it fails.
#[test]
fn an_uploaded_event_that_another_client_deletes_before_the_next_refresh_goes() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    fixture.refusal.0.lock().unwrap().no_changes = true;
    fixture.upload_and_refresh();

    let account_id = fixture.server.account_id();
    let id = fixture.client.events(&account_id).unwrap()[0].id.clone();
    let id = id.expect("an event has an id");
    assert_eq!(fixture.cached(dinner.as_str()), "");
    assert!(fixture.cached(id.as_str()).contains("Dinner"));
    fixture.client.event_destroy(&account_id, &id).unwrap();
    fixture.refusal.0.lock().unwrap().no_changes = false;
    fixture.upload_and_refresh();

    assert_eq!(fixture.cached(id.as_str()), "");
}

#[test]
fn a_refused_offline_edit_waits_and_does_not_stop_the_other_changes() {
    let (fixture, [standup, lunch, review]) = refused_with_other_changes();

    fixture.upload_and_refresh();

    assert_the_edit_waits(&fixture, &standup);
    assert!(
        fixture.server_has(&["Lunch", "goodword"]),
        "the lunch was not uploaded"
    );
    assert_eq!(fixture.offline_state(&lunch), E_OFFLINE_STATE_SYNCED);
    assert!(
        fixture.cached(review.as_str()).contains("Review"),
        "the refresh did not bring the review"
    );
    assert_eq!(fixture.notices(), [notice_of_the_standup()]);

    // The next upload tries the edit again, and the user gets no second notice.
    let answers = fixture.refusal.answers();
    fixture.upload_and_refresh();
    assert!(fixture.refusal.answers() > answers, "no second try");
    assert_the_edit_waits(&fixture, &standup);
    assert_eq!(fixture.notices(), [notice_of_the_standup()]);
}

#[test]
fn a_refused_offline_edit_goes_to_the_server_when_the_server_takes_it() {
    let (fixture, [standup, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();
    fixture.refusal.accept();

    for _ in 0..2 {
        fixture.upload_and_refresh();
        assert!(fixture.server_has(&["Standup", BAD]));
        assert_eq!(fixture.offline_state(&standup), E_OFFLINE_STATE_SYNCED);
    }
}

#[test]
fn a_new_reason_gives_a_new_notice() {
    let (fixture, _) = refused_with_other_changes();
    fixture.upload_and_refresh();
    fixture.refusal.refuse("overQuota", "the server is full");

    fixture.upload_and_refresh();

    let second = notice_of("Standup", "the server is full");
    assert_eq!(fixture.notices(), [notice_of_the_standup(), second]);
}

#[test]
fn a_refused_offline_edit_survives_a_full_listing_of_the_same_server_copy() {
    let (fixture, [standup, ..]) = refused_with_other_changes();
    for _ in 0..2 {
        fixture.forget_the_sync_tag();
        fixture.upload_and_refresh();
        assert_the_edit_waits(&fixture, &standup);
    }
}

/// The cache keeps the two server versions, and so does each entry of the listing.
#[test]
fn a_full_listing_keeps_a_refused_edit_of_an_event_with_an_earlier_server_version() {
    let fixture = Fixture::start();
    let standup = fixture.add_event("Standup");
    fixture.upload_and_refresh();
    let patch = json!({ "title": "Long standup" });
    fixture
        .client
        .event_update(&fixture.server.account_id(), &standup, patch)
        .expect("the server took the change");
    fixture.upload_and_refresh();
    fixture.edit_offline(&standup, &format!("DESCRIPTION:{BAD}"));
    fixture.refusal.refuse("invalidProperties", "");
    fixture.forget_the_sync_tag();

    fixture.upload_and_refresh();

    assert_the_edit_waits(&fixture, &standup);
}

#[test]
fn a_newer_server_copy_replaces_a_refused_offline_edit() {
    for full_listing in [false, true] {
        let (fixture, [standup, ..]) = refused_with_other_changes();
        fixture.upload_and_refresh();
        // A different property, so that the upload still sends the refused text.
        let patch = json!({ "color": "red", "title": "Long standup" });
        fixture
            .client
            .event_update(&fixture.server.account_id(), &standup, patch)
            .expect("the server took the change");
        if full_listing {
            fixture.forget_the_sync_tag();
        }

        for _ in 0..2 {
            fixture.upload_and_refresh();
            let cached = fixture.cached(standup.as_str());
            assert!(
                cached.contains("Long standup"),
                "full listing: {full_listing}"
            );
            assert!(!cached.contains(BAD), "full listing: {full_listing}");
            assert_eq!(fixture.offline_state(&standup), E_OFFLINE_STATE_SYNCED);
        }
        assert_eq!(fixture.notices(), [notice_of_the_standup()]);

        // The wait ended, so a new refused edit gives a new notice.
        fixture.edit_offline(&standup, &format!("DESCRIPTION:{BAD}"));
        fixture.upload_and_refresh();
        assert_the_edit_waits(&fixture, &standup);
        assert_eq!(fixture.notices().len(), 2);
    }
}

#[test]
fn a_refused_offline_create_waits_and_does_not_stop_the_other_changes() {
    let (fixture, [_, _, review]) = refused_with_other_changes();
    let dinner = fixture.create_offline();

    for full_listing in [false, false, true] {
        if full_listing {
            fixture.forget_the_sync_tag();
        }
        fixture.upload_and_refresh();

        assert!(
            fixture.cached(dinner.as_str()).contains(BAD),
            "the event is lost"
        );
        assert_eq!(
            fixture.offline_state(&dinner),
            E_OFFLINE_STATE_LOCALLY_CREATED
        );
        assert!(!fixture.server_has(&["Dinner"]));
        assert!(fixture.server_has(&["Lunch", "goodword"]));
        assert!(fixture.cached(review.as_str()).contains("Review"));
        let of_dinner = notice_of("Dinner", "the word is not permitted");
        let notices = fixture.notices();
        assert_eq!(notices.iter().filter(|text| **text == of_dinner).count(), 1);
    }
}

#[test]
fn a_change_that_the_backend_cannot_send_does_not_stop_the_other_changes() {
    let (fixture, [standup, lunch, review]) = refused_with_other_changes();
    fixture.refusal.accept();
    // An occurrence of a series that is not in the calendar.
    fixture.save_offline(
        "BEGIN:VEVENT\r\nUID:local-2\r\nDTSTAMP:20261201T000000Z\r\n\
         RECURRENCE-ID:20261230T100000Z\r\nDTSTART:20261230T120000Z\r\n\
         DTEND:20261230T130000Z\r\nSUMMARY:Guest talk\r\nEND:VEVENT\r\n",
        None,
    );
    let row = Id::new("local-2\n20261230T100000Z");
    assert_eq!(fixture.offline_state(&row), E_OFFLINE_STATE_LOCALLY_CREATED);

    for _ in 0..2 {
        fixture.upload_and_refresh();

        assert_eq!(fixture.offline_state(&row), E_OFFLINE_STATE_LOCALLY_CREATED);
        for id in [&standup, &lunch, &review] {
            assert_eq!(fixture.offline_state(id), E_OFFLINE_STATE_SYNCED);
        }
        assert_eq!(fixture.notices(), [notice_of("Guest talk", NO_SERIES)]);
    }
}

#[test]
fn an_import_of_one_day_without_its_series_tells_the_reason() {
    let fixture = Fixture::start();

    let answer = fixture.receive(
        "BEGIN:VEVENT\r\nUID:other-series\r\nDTSTAMP:20261201T000000Z\r\n\
         RECURRENCE-ID:20261230T100000Z\r\nDTSTART:20261230T120000Z\r\n\
         DTEND:20261230T130000Z\r\nSUMMARY:Guest talk\r\nEND:VEVENT\r\n",
    );

    let error = answer.unwrap_err();
    assert!(error.contains(NO_SERIES), "{error}");
    assert!(!fixture.server_has(&["Guest talk"]));
}

#[test]
fn an_offline_edit_that_the_server_can_take_later_stops_the_upload_and_waits() {
    for unavailable in [false, true] {
        let (fixture, [standup, _, review]) = refused_with_other_changes();
        fixture.refusal.refuse("rateLimit", "slow down");
        if unavailable {
            fixture.refusal.be_unavailable();
        }

        fixture.upload_and_refresh();

        assert_the_edit_waits(&fixture, &standup);
        assert_eq!(fixture.offline_state(&review), E_OFFLINE_STATE_UNKNOWN);
        // EDS itself reports the refresh that failed.
        let notices = fixture.notices();
        assert!(
            !notices
                .iter()
                .any(|notice| notice.contains("only on this computer")),
            "{notices:?}"
        );
    }
}

#[test]
fn a_refused_save_with_a_connection_gives_the_error_to_the_client() {
    let (fixture, [standup, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();

    // The event still waits for an upload, but this save comes from a client.
    let ical = with_line(&fixture.cached(standup.as_str()), "LOCATION:Room 1");
    let error = fixture.modify(&ical, E_CAL_OBJ_MOD_ALL).unwrap_err();

    assert!(error.contains("the word is not permitted"), "{error}");
    assert_the_edit_waits(&fixture, &standup);
    assert!(!fixture.cached(standup.as_str()).contains("Room 1"));
    assert_eq!(fixture.notices(), [notice_of_the_standup()]);
}

#[test]
fn a_refused_import_over_a_waiting_event_gives_the_error_to_the_client() {
    let (fixture, [standup, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();

    let ical = with_line(&fixture.cached(standup.as_str()), "LOCATION:Room 1");
    let error = fixture.receive(&ical).unwrap_err();

    assert!(error.contains("the word is not permitted"), "{error}");
    assert_the_edit_waits(&fixture, &standup);
    assert!(!fixture.cached(standup.as_str()).contains("Room 1"));
}

#[test]
fn a_corrected_save_with_a_connection_ends_the_wait() {
    let (fixture, [standup, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();

    let ical = fixture.cached(standup.as_str()).replace(BAD, "corrected");
    fixture.modify(&ical, E_CAL_OBJ_MOD_ALL).expect("the save");

    for _ in 0..2 {
        assert!(fixture.server_has(&["Standup", "corrected"]));
        assert_eq!(fixture.offline_state(&standup), E_OFFLINE_STATE_SYNCED);
        fixture.upload_and_refresh();
    }
}

#[test]
fn a_corrected_save_of_a_refused_create_makes_one_event_on_the_server() {
    let (fixture, _) = refused_with_other_changes();
    let dinner = fixture.create_offline();
    fixture.upload_and_refresh();

    let ical = fixture.cached(dinner.as_str()).replace(BAD, "corrected");
    fixture.modify(&ical, E_CAL_OBJ_MOD_ALL).expect("the save");
    fixture.upload_and_refresh();

    let events = fixture.events_on_the_server();
    let dinners: Vec<_> = events
        .iter()
        .filter(|event| event.contains("Dinner"))
        .collect();
    assert_eq!(dinners.len(), 1, "{dinners:?}");
    assert!(dinners[0].contains("corrected"));
    assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);
    let cached = fixture.backend.cached_components();
    let cached = cached.values().filter(|ical| ical.contains("Dinner"));
    assert_eq!(cached.count(), 1);
}

/// EDS marked the row as synchronised, and Evolution stopped before the backend corrected it.
#[test]
fn a_refused_create_still_waits_when_evolution_stops_at_the_end_of_the_upload() {
    let (fixture, _) = refused_with_other_changes();
    let dinner = fixture.create_offline();
    fixture.note_a_refusal(&dinner, Pending::Created);
    // SAFETY: a live cache.
    let ok = unsafe {
        let cache = fixture.backend.cache.cast();
        e_cache_clear_offline_changes(cache, ptr::null_mut(), ptr::null_mut())
    };
    assert_eq!(ok, GTRUE);
    assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_SYNCED);

    // The next offline edit of the row makes it "modified", but the server never had it.
    let ical = fixture.cached(dinner.as_str()).replace(BAD, "corrected");
    fixture.save_offline(&ical, None);
    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Dinner", "corrected"]));
    assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);
}

#[test]
fn an_offline_edit_of_one_occurrence_changes_the_series_on_the_server() {
    let fixture = Fixture::start();
    let series = fixture.add_series();
    fixture.upload_and_refresh();
    fixture.edit_occurrence_offline(&series, "DESCRIPTION:legs");

    fixture.upload_and_refresh();

    let events = fixture.events_on_the_server();
    assert_eq!(events.len(), 1, "the upload made a second series");
    assert!(events[0].contains("legs"), "{events:?}");
}

#[test]
fn a_refused_offline_edit_of_one_occurrence_waits_with_its_series() {
    let fixture = Fixture::start();
    let series = fixture.add_series();
    fixture.upload_and_refresh();
    fixture.edit_occurrence_offline(&series, &format!("DESCRIPTION:{BAD}"));
    fixture
        .refusal
        .refuse("invalidProperties", "the word is not permitted");
    let occurrence = Id::new(format!("{series}\n20261229T100000Z"));

    for full_listing in [false, true] {
        if full_listing {
            fixture.forget_the_sync_tag();
        }
        fixture.upload_and_refresh();

        for row in [&series, &occurrence] {
            assert_eq!(fixture.offline_state(row), E_OFFLINE_STATE_LOCALLY_MODIFIED);
        }
        let cached = fixture.backend.cached_components();
        assert_eq!(cached.len(), 2, "{cached:?}");
        assert!(cached.values().any(|ical| ical.contains(BAD)));
        assert_eq!(
            fixture.notices(),
            [notice_of("Gym", "the word is not permitted")]
        );
    }

    fixture.refusal.accept();
    fixture.upload_and_refresh();
    let events = fixture.events_on_the_server();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].contains(BAD));
    for row in [&series, &occurrence] {
        assert_eq!(fixture.offline_state(row), E_OFFLINE_STATE_SYNCED);
    }
}

#[test]
fn a_refused_delete_of_one_occurrence_with_a_connection_gives_the_error_to_the_client() {
    let fixture = Fixture::start();
    let series = fixture.add_series();
    fixture.upload_and_refresh();
    fixture.edit_offline(&series, &format!("DESCRIPTION:{BAD}"));
    fixture
        .refusal
        .refuse("invalidProperties", "the word is not permitted");
    fixture.upload_and_refresh();

    let error = fixture
        .remove_occurrence(&series, "20261230T100000Z")
        .unwrap_err();

    assert!(error.contains("the word is not permitted"), "{error}");
    assert!(!fixture.cached(series.as_str()).contains("EXDATE"));
}

/// The upload stopped at another event after the refusal, so no refresh followed.
#[test]
fn a_save_after_an_upload_that_stopped_ends_the_wait() {
    let (fixture, [standup, ..]) = refused_with_other_changes();
    fixture.note_a_refusal(&standup, Pending::Modified);

    let ical = fixture.cached(standup.as_str()).replace(BAD, "corrected");
    fixture.modify(&ical, E_CAL_OBJ_MOD_ALL).expect("the save");
    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Standup", "corrected"]));
    assert_eq!(fixture.offline_state(&standup), E_OFFLINE_STATE_SYNCED);
}

#[test]
fn a_refused_delete_of_an_event_with_a_refused_edit_ends_the_wait() {
    let (fixture, [standup, ..]) = refused_with_other_changes();
    fixture.note_a_refusal(&standup, Pending::Modified);
    let uid = CString::new(standup.as_str()).unwrap();
    // SAFETY: a live cache and a NUL-terminated string.
    let ok = unsafe {
        e_cal_cache_remove_component(
            fixture.backend.cache,
            uid.as_ptr(),
            ptr::null(),
            0,
            E_CACHE_IS_OFFLINE,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(ok, GTRUE);
    fixture.refusal.refuse_deletes();

    fixture.upload_and_refresh();

    let cached = fixture.cached(standup.as_str());
    assert!(cached.contains("Standup"), "the event did not come back");
    assert!(!cached.contains(BAD), "{cached}");
    assert_eq!(fixture.offline_state(&standup), E_OFFLINE_STATE_SYNCED);
}

#[test]
fn an_offline_edit_of_an_event_that_another_client_deleted_does_not_stop_the_upload() {
    for full_listing in [false, true] {
        let (fixture, [standup, lunch, review]) = refused_with_other_changes();
        fixture
            .client
            .event_destroy(&fixture.server.account_id(), &standup)
            .expect("the server deleted the event");
        if full_listing {
            fixture.forget_the_sync_tag();
        }

        // A client gets the error, and its earlier edit stays.
        let ical = with_line(&fixture.cached(standup.as_str()), "LOCATION:Room 1");
        fixture.modify(&ical, E_CAL_OBJ_MOD_ALL).unwrap_err();
        assert_the_edit_waits(&fixture, &standup);
        assert!(fixture.notices().is_empty());

        fixture.upload_and_refresh();

        assert_eq!(fixture.offline_state(&standup), E_OFFLINE_STATE_UNKNOWN);
        assert_eq!(fixture.offline_state(&lunch), E_OFFLINE_STATE_SYNCED);
        assert!(fixture.server_has(&["Lunch", "goodword"]));
        assert!(fixture.cached(review.as_str()).contains("Review"));
        assert_eq!(
            fixture.notices(),
            ["The event “Standup” was deleted on the server, so your change to it was not saved"]
        );
    }
}

/// The editor was open while the server got more versions than the cache keeps.
#[test]
fn an_offline_edit_of_a_version_that_the_cache_does_not_keep_waits() {
    let (fixture, [standup, lunch, review]) = refused_with_other_changes();
    let ical: String = fixture
        .cached(standup.as_str())
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("X-JMAP-BASE"))
        .collect();
    let extra = fixture.extra(standup.as_str());
    fixture.save_offline(&with_line(&ical, "X-JMAP-BASE:0123"), extra.as_deref());

    for _ in 0..2 {
        fixture.upload_and_refresh();

        assert_the_edit_waits(&fixture, &standup);
        assert_eq!(fixture.offline_state(&lunch), E_OFFLINE_STATE_SYNCED);
        assert!(fixture.cached(review.as_str()).contains("Review"));
        let notices = fixture.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("only on this computer"), "{notices:?}");
    }
}

/// The server makes the event, and either the create answer is lost or the read after it fails.
#[test]
fn an_offline_event_whose_create_got_no_usable_answer_is_made_only_once() {
    // With a lost answer, the next upload finds the event. With unusable reads, the create ends
    // at once because `CalendarEvent/set` already returned the server id.
    for (lost, uploads) in [(true, 1), (false, 3)] {
        let fixture = Fixture::start();
        let dinner = fixture.create_offline();
        {
            let mut refused = fixture.refusal.0.lock().unwrap();
            refused.lose_create_answers = lost;
            refused.unusable_reads = !lost;
        }

        let expected_state = if lost {
            E_OFFLINE_STATE_LOCALLY_CREATED
        } else {
            E_OFFLINE_STATE_UNKNOWN
        };
        for _ in 0..uploads {
            fixture.upload_and_refresh();
            assert_eq!(fixture.events_on_the_server().len(), 1, "lost: {lost}");
            assert_eq!(fixture.offline_state(&dinner), expected_state);
        }

        // The user goes on with the event.
        let cached = fixture.backend.cached_components();
        assert_eq!(cached.len(), 1, "{cached:?}");
        let uid = cached.keys().next().unwrap().trim().to_owned();
        fixture.save_offline(
            &with_line(&fixture.cached(&uid), "LOCATION:Roma"),
            fixture.extra(&uid).as_deref(),
        );
        *fixture.refusal.0.lock().unwrap() = Refused::default();
        fixture.upload_and_refresh();

        assert_eq!(fixture.events_on_the_server().len(), 1, "lost: {lost}");
        assert!(fixture.server_has(&["Dinner", "Roma"]));
        assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);
        let cached = fixture.backend.cached_components();
        assert_eq!(cached.len(), 1, "{cached:?}");
        assert!(cached.values().all(|ical| ical.contains("Roma")));
    }
}

/// Adds a weekly meeting with a guest offline. The server makes it, but its answer gets lost.
fn meeting_with_a_lost_answer() -> (Fixture, Id) {
    let fixture = Fixture::start();
    fixture.save_offline(
        "BEGIN:VEVENT\r\nUID:local-1\r\nDTSTAMP:20261201T000000Z\r\n\
         DTSTART:20261230T100000Z\r\nDTEND:20261230T110000Z\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:Planning\r\n\
         ORGANIZER;CN=Olga:mailto:olga@example.com\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:mailto:olga@example.com\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:vera@example.com\r\nEND:VEVENT\r\n",
        None,
    );
    fixture.refusal.0.lock().unwrap().lose_create_answers = true;
    fixture.upload_and_refresh();
    *fixture.refusal.0.lock().unwrap() = Refused::default();
    let events = fixture
        .client
        .events(&fixture.server.account_id())
        .expect("the server answers");
    let [event] = events.as_slice() else {
        panic!("not one event: {events:?}");
    };
    let id = event.id.clone().expect("the event has an id");
    (fixture, id)
}

/// Before the second upload, the guest answers and another client changes the event.
#[test]
fn a_second_upload_of_a_new_event_sends_only_what_the_user_changed_after_the_first() {
    for edited in [false, true] {
        let (fixture, id) = meeting_with_a_lost_answer();
        let account_id = fixture.server.account_id();
        let read = || {
            let event = fixture
                .client
                .event_get(&account_id, std::slice::from_ref(&id))
                .expect("the server answers")
                .list
                .remove(0);
            serde_json::to_value(event).unwrap()
        };
        let participants = read()["participants"].clone();
        let (vera, _) = participants
            .as_object()
            .expect("the meeting has guests")
            .iter()
            .find(|(_, guest)| guest["calendarAddress"] == "mailto:vera@example.com")
            .expect("Vera is a guest");
        let patch = json!({
            "title": "Planning, room 2",
            format!("participants/{vera}/participationStatus"): "accepted",
            "recurrenceOverrides/2027-01-06T10:00:00": { "excluded": true },
        });
        fixture
            .client
            .event_update(&account_id, &id, patch)
            .unwrap();
        let before = read();
        if edited {
            fixture.save_offline(
                &with_line(&fixture.cached("local-1"), "LOCATION:Roma"),
                fixture.extra("local-1").as_deref(),
            );
        }

        fixture.upload_and_refresh();

        let after = read();
        for name in ["title", "participants", "recurrenceOverrides"] {
            assert_eq!(after[name], before[name], "{name}, edited: {edited}");
        }
        assert_eq!(after.to_string().contains("Roma"), edited);
        assert_eq!(edited, after != before);
        let cached = fixture.backend.cached_components();
        assert!(
            cached.values().all(|ical| ical.contains("room 2")),
            "{cached:?}"
        );
    }
}

/// The first upload does not get to the server, so its text is no base for the next one.
#[test]
fn an_upload_after_a_create_that_did_not_land_sends_the_new_text() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    fixture.refusal.refuse("serverFail", "try again");
    fixture.refusal.be_unavailable();
    fixture.upload_and_refresh();
    assert_eq!(
        fixture.offline_state(&dinner),
        E_OFFLINE_STATE_LOCALLY_CREATED
    );
    assert!(fixture.events_on_the_server().is_empty());

    // The second upload lands with a new title, and its answer gets lost.
    let first = fixture.cached("local-1");
    let second = first.replace("SUMMARY:Dinner", "SUMMARY:Supper");
    fixture.save_offline(&second, fixture.extra("local-1").as_deref());
    *fixture.refusal.0.lock().unwrap() = Refused {
        lose_create_answers: true,
        ..Refused::default()
    };
    fixture.upload_and_refresh();
    assert!(fixture.server_has(&["Supper"]));

    // The user takes the first title again.
    fixture.save_offline(&first, fixture.extra("local-1").as_deref());
    *fixture.refusal.0.lock().unwrap() = Refused::default();
    fixture.upload_and_refresh();

    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert!(fixture.server_has(&["Dinner"]));
}

/// The standup, the lunch and the review in the cache, with the account changed to `new` after that.
///
/// Three other events on the new server have the same ids and the same state.
fn with_changed_server(new: &common::Fixture) -> (Fixture, [Id; 3]) {
    with_changed_server_after(new, |_, _| {})
}

/// As [`with_changed_server`], with `on_the_old_server` before the change.
fn with_changed_server_after(
    new: &common::Fixture,
    on_the_old_server: impl FnOnce(&Fixture, &[Id; 3]),
) -> (Fixture, [Id; 3]) {
    let fixture = Fixture::start();
    let old_ids = ["Standup", "Lunch", "Review"].map(|title| fixture.add_event(title));
    fixture.upload_and_refresh();
    on_the_old_server(&fixture, &old_ids);
    let new_ids =
        ["Zoo", "Yoga", "Xmas"].map(|title| new.seed_default(title, "2026-12-29T10:00:00"));
    assert_eq!(old_ids, new_ids, "the servers must give equal ids");
    fixture.change_server(&new.server, &new.ours);
    (fixture, old_ids)
}

fn events_of(new: &common::Fixture) -> Vec<String> {
    let events = new.client().events(&new.account_id);
    events
        .expect("the server answers")
        .iter()
        .map(|event| serde_json::to_string(event).unwrap())
        .collect()
}

#[test]
fn an_offline_change_for_the_old_server_changes_no_event_on_the_new_server() {
    let new = common::Fixture::start();
    let (fixture, [standup, lunch, review]) = with_changed_server(&new);
    let before = events_of(&new);
    fixture.edit_offline(&standup, "DESCRIPTION:for the old server");
    fixture.delete_offline(&lunch);
    let dinner = fixture.create_offline();

    // A push refresh uploads nothing. The changes still wait after it.
    fixture.backend.refresh();
    assert_eq!(events_of(&new), before);
    fixture.upload_and_refresh();

    let mut after = events_of(&new);
    after.retain(|event| !event.contains("Dinner"));
    assert_eq!(after, before);
    assert_eq!(events_of(&new).len(), 4, "the dinner waits for any server");
    for (id, title) in [(&standup, "Zoo"), (&lunch, "Yoga"), (&review, "Xmas")] {
        assert!(fixture.cached(id.as_str()).contains(title), "{title}");
        assert_eq!(fixture.offline_state(id), E_OFFLINE_STATE_SYNCED);
    }
    assert_eq!(fixture.cached(dinner.as_str()), "", "the server gave an id");
    assert_eq!(
        fixture.notices(),
        ["The event “Standup” was deleted on the server, so your change to it was not saved"]
    );
}

#[test]
fn a_save_before_the_first_refresh_from_the_new_server_gives_an_error() {
    let new = common::Fixture::start();
    let (fixture, [standup, ..]) = with_changed_server(&new);
    let before = events_of(&new);

    let edited = with_line(
        &fixture.cached(standup.as_str()),
        "DESCRIPTION:for the old server",
    );
    let saved = fixture.modify(&edited, E_CAL_OBJ_MOD_ALL);

    assert!(saved.is_err(), "{saved:?}");
    assert_eq!(events_of(&new), before);
}

#[test]
fn an_edit_after_a_failed_listing_changes_no_event_on_the_new_server() {
    let new = common::Fixture::start();
    let (fixture, [standup, lunch, _]) = with_changed_server(&new);
    let before = events_of(&new);
    // The cache commits also a refresh that fails.
    new.server
        .fail_next_method_with_status("CalendarEvent/get", 500);
    let refreshed = fixture.backend.refresh_with(ptr::null_mut());
    assert!(refreshed.is_err(), "{refreshed:?}");
    assert!(fixture.cached(standup.as_str()).contains("Standup"));

    fixture.edit_offline(&standup, "DESCRIPTION:for the old server");
    fixture.delete_offline(&lunch);
    fixture.upload_and_refresh();

    assert_eq!(events_of(&new), before);
    assert!(fixture.cached(standup.as_str()).contains("Zoo"));
    assert!(fixture.cached(lunch.as_str()).contains("Yoga"));
}

#[test]
fn a_refused_edit_for_the_old_server_changes_no_event_on_the_new_server() {
    let new = common::Fixture::start();
    let (fixture, [standup, ..]) = with_changed_server_after(&new, |fixture, [standup, ..]| {
        fixture.edit_offline(standup, &format!("DESCRIPTION:{BAD}"));
        fixture.refusal.refuse("invalidProperties", "");
        fixture.upload_and_refresh();
        assert_the_edit_waits(fixture, standup);
    });
    let before = events_of(&new);

    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_eq!(events_of(&new), before);
    assert!(fixture.cached(standup.as_str()).contains("Zoo"));
}

#[test]
fn an_edit_after_the_first_listing_goes_to_the_new_server() {
    let new = common::Fixture::start();
    let (fixture, [standup, ..]) = with_changed_server(&new);
    fixture.upload_and_refresh();

    fixture.edit_offline(&standup, "DESCRIPTION:for the new server");
    fixture.upload_and_refresh();

    let events = events_of(&new);
    let has_the_edit =
        |event: &String| event.contains("Zoo") && event.contains("for the new server");
    assert!(events.iter().any(has_the_edit), "{events:#?}");
    assert_eq!(fixture.notices(), [""; 0]);
}

/// A new event that waits offline, and the text that its open editor saves.
fn new_event_with_an_open_editor() -> (Fixture, Id, String) {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    let edited = fixture.cached(dinner.as_str()).replace(BAD, "corrected");
    fixture.refusal.0.lock().unwrap().create_delay = Duration::from_millis(400);
    (fixture, dinner, edited)
}

fn assert_one_corrected_dinner(fixture: &Fixture, dinner: &Id) {
    fixture.upload_and_refresh();
    let events = fixture.events_on_the_server();
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(events[0].contains("corrected"), "{events:#?}");
    let cached = fixture.backend.cached_components();
    assert_eq!(cached.len(), 1, "{cached:?}");
    assert!(cached.values().all(|ical| ical.contains("corrected")));
    assert_eq!(fixture.offline_state(dinner), E_OFFLINE_STATE_UNKNOWN);
    assert_eq!(fixture.notices(), [""; 0]);
}

#[test]
fn an_edit_during_the_upload_of_its_event_makes_no_second_event() {
    let (fixture, dinner, edited) = new_event_with_an_open_editor();

    let saved = thread::scope(|scope| {
        scope.spawn(|| fixture.upload_and_refresh());
        thread::sleep(Duration::from_millis(200));
        fixture.modify(&edited, E_CAL_OBJ_MOD_ALL)
    });

    assert_eq!(saved, Ok(()));
    assert_one_corrected_dinner(&fixture, &dinner);
}

/// The upload replaces the row of the event. A save in that moment finds the new row.
#[test]
fn a_save_while_the_upload_replaces_the_row_works() {
    for wait in 0..12 {
        let (fixture, dinner, edited) = new_event_with_an_open_editor();

        let saved = thread::scope(|scope| {
            scope.spawn(|| fixture.upload_and_refresh());
            while fixture.events_on_the_server().is_empty() {
                thread::sleep(Duration::from_millis(1));
            }
            thread::sleep(Duration::from_millis(3 * wait));
            fixture.modify(&edited, E_CAL_OBJ_MOD_ALL)
        });

        assert_eq!(saved, Ok(()), "{wait}");
        assert_one_corrected_dinner(&fixture, &dinner);
    }
}

#[test]
fn an_upload_during_an_edit_of_its_event_does_not_undo_the_edit() {
    let (fixture, dinner, edited) = new_event_with_an_open_editor();

    let saved = thread::scope(|scope| {
        let edit = scope.spawn(|| fixture.modify(&edited, E_CAL_OBJ_MOD_ALL));
        thread::sleep(Duration::from_millis(200));
        fixture.upload_and_refresh();
        edit.join().unwrap()
    });

    assert_eq!(saved, Ok(()));
    assert_one_corrected_dinner(&fixture, &dinner);
}

impl Fixture {
    /// Runs `save_component_sync` as EDS does it, with `ical` as the only component.
    /// The rows of the cache stay. Gives the server id.
    fn save_only(&self, ical: &str, overwrite: bool, by_client: bool) -> Option<String> {
        let _save = by_client.then(ClientSave::start);
        let ical = CString::new(ical).unwrap();
        let (mut id, mut extra, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        // SAFETY: a live backend, a list that this function owns, and valid out pointers.
        unsafe {
            let component = e_cal_component_new_from_string(ical.as_ptr());
            let instances = g_slist_prepend(ptr::null_mut(), component.cast());
            let ok = e_cal_meta_backend_save_component_sync(
                self.backend.raw,
                overwrite.into(),
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                instances,
                ptr::null(),
                0,
                &mut id,
                &mut extra,
                ptr::null_mut(),
                &mut error,
            );
            e_util_free_nullable_object_slist(instances);
            assert_eq!(result(error), Ok(()));
            assert_eq!(ok, GTRUE);
            drop(take_string(extra));
            take_string(id)
        }
    }

    /// Adds a location to the event `id`, as a different client does it.
    fn move_to_roma(&self, id: &str) {
        let patch = json!({ "locations": { "1": { "@type": "Location", "name": "Roma" } } });
        self.client
            .event_update(&self.server.account_id(), &Id::new(id), patch)
            .unwrap();
    }
}

/// The upload read the row before the edit reached the server, and EDS did not remove the row yet.
#[test]
fn an_upload_with_the_old_text_does_not_undo_an_edit_that_the_server_has() {
    let file = std::env::temp_dir().join(format!("jmap-upload-race-{}.txt", std::process::id()));
    std::fs::write(&file, "menu").unwrap();
    let attach = format!("ATTACH:file://{}", file.display());
    // The edit keeps the line, or removes it.
    for (line, keeps) in [("CLASS:PRIVATE", true), (&attach, true), (&attach, false)] {
        let fixture = Fixture::start();
        let dinner = fixture.create_offline();
        let old = with_line(&fixture.cached(dinner.as_str()), line);
        fixture.save_offline(&old, None);

        let text = if keeps {
            &old
        } else {
            &fixture
                .cached("local-1")
                .replace(&format!("{line}\r\n"), "")
        };
        let edited = text.replace(BAD, "corrected");
        assert_eq!(edited.contains(line), keeps);
        let id = fixture.save_only(&edited, true, true).expect("an id");
        fixture.move_to_roma(&id);
        let before = fixture.events_on_the_server();
        assert_eq!(
            before[0].contains("\"links\""),
            line == attach && keeps,
            "{before:?}"
        );
        let uploaded = fixture.save_only(&old, false, false);

        assert_eq!(uploaded.as_deref(), Some(id.as_str()), "{line}");
        assert_eq!(fixture.events_on_the_server(), before, "{line}");
        assert!(fixture.server_has(&["corrected", "Roma"]), "{before:#?}");
    }
    std::fs::remove_file(&file).unwrap();
}

/// The edit waited for the upload, and EDS did not remove the row yet.
#[test]
fn an_edit_after_the_upload_keeps_a_change_of_another_client() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    let old = fixture.cached(dinner.as_str());

    let id = fixture.save_only(&old, false, false).expect("an id");
    fixture.move_to_roma(&id);
    let saved = fixture.save_only(&old.replace(BAD, "corrected"), true, true);

    assert_eq!(saved.as_deref(), Some(id.as_str()));
    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert!(fixture.server_has(&["corrected", "Roma"]));
}

/// EDS read the row, then the upload ended and EDS removed the row.
#[test]
fn a_save_of_a_row_that_is_gone_changes_the_uploaded_event_only_for_a_client() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    let old = fixture.cached(dinner.as_str());
    fixture.upload_and_refresh();
    assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);

    let saved = fixture.save_only(&old.replace(BAD, "corrected"), true, true);

    assert!(saved.is_some());
    // An upload that read the row before that has nothing to send.
    assert_eq!(fixture.save_only(&old, false, false), None);
    let events = fixture.events_on_the_server();
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(events[0].contains("corrected"));
}

/// The user imports the same event again, after another client deleted it.
#[test]
fn a_new_event_with_the_uid_of_an_earlier_upload_goes_to_the_server() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    fixture.upload_and_refresh();
    let id = fixture.backend.cached_components().into_keys().next();
    let id = Id::new(id.expect("the event is in the cache").trim());
    fixture
        .client
        .event_destroy(&fixture.server.account_id(), &id)
        .unwrap();
    fixture.upload_and_refresh();
    assert!(fixture.events_on_the_server().is_empty());

    fixture.create_offline();
    fixture.upload_and_refresh();

    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);
}

impl Fixture {
    /// Deletes the event `id` as a client does it, with a connection.
    fn delete(&self, id: &Id) -> Result<(), String> {
        self.delete_all(&[id])
    }

    /// Deletes the events `ids` with one call of a client.
    fn delete_all(&self, ids: &[&Id]) -> Result<(), String> {
        // SAFETY: as `remove_occurrence`, with ids that have no recurrence id.
        unsafe {
            let ids = ids.iter().rev().fold(ptr::null_mut(), |list, id| {
                let uid = CString::new(id.as_str()).unwrap();
                let id = e_cal_component_id_new(uid.as_ptr(), ptr::null());
                g_slist_prepend(list, id.cast())
            });
            let (mut old, mut new, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            e_cal_backend_sync_remove_objects(
                self.backend.raw.cast::<ECalBackendSync>(),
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
            g_slist_free_full(ids, Some(e_cal_component_id_free));
            result(error)
        }
    }
}

#[test]
fn a_new_event_that_the_user_deletes_during_its_upload_stays_deleted() {
    let (fixture, dinner, _) = new_event_with_an_open_editor();
    fixture.connect(true);

    let deleted = thread::scope(|scope| {
        scope.spawn(|| fixture.upload_and_refresh());
        thread::sleep(Duration::from_millis(200));
        fixture.delete(&dinner)
    });
    fixture.upload_and_refresh();

    assert_eq!(deleted, Ok(()));
    // The upload can have invited guests, so the server must tell them.
    assert_eq!(fixture.refusal.0.lock().unwrap().deletions, [true]);
    let cached = fixture.backend.cached_components();
    assert!(cached.is_empty(), "{cached:?}");
    assert_eq!(fixture.events_on_the_server(), [""; 0]);
}

/// The upload replaces the row of the event. A deletion in that moment finds the new row.
#[test]
fn a_deletion_while_the_upload_replaces_the_row_works() {
    for wait in 0..12 {
        let (fixture, dinner, _) = new_event_with_an_open_editor();
        fixture.connect(true);

        let deleted = thread::scope(|scope| {
            scope.spawn(|| fixture.upload_and_refresh());
            while fixture.events_on_the_server().is_empty() {
                thread::sleep(Duration::from_millis(1));
            }
            thread::sleep(Duration::from_millis(3 * wait));
            fixture.delete(&dinner)
        });
        fixture.upload_and_refresh();

        assert_eq!(deleted, Ok(()), "{wait}");
        let cached = fixture.backend.cached_components();
        assert!(cached.is_empty(), "{wait}: {cached:?}");
        assert_eq!(fixture.events_on_the_server(), [""; 0], "{wait}");
    }
}

/// The question "delete this event?" stays open until EDS replaced the row.
#[test]
fn a_deletion_with_the_old_uid_after_the_upload_deletes_the_uploaded_event() {
    for is_online in [true, false] {
        let fixture = Fixture::start();
        let dinner = fixture.create_offline();
        fixture.upload_and_refresh();
        assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);
        fixture.set_online(is_online);

        let deleted = fixture.delete(&dinner);
        let again = fixture.delete(&dinner);

        assert_eq!(deleted, Ok(()), "{is_online}");
        assert!(again.is_err(), "{is_online}");
        let cached = fixture.backend.cached_components();
        assert!(cached.is_empty(), "{is_online}: {cached:?}");
        fixture.set_online(true);
        fixture.upload_and_refresh();
        assert_eq!(fixture.events_on_the_server(), [""; 0], "{is_online}");
    }
}

#[test]
fn a_deletion_of_one_occurrence_with_the_old_uid_keeps_the_uploaded_series() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    let ical = fixture.cached(dinner.as_str()).replace(BAD, "good");
    fixture.save_offline(&with_line(&ical, "RRULE:FREQ=DAILY;COUNT=5"), None);
    fixture.upload_and_refresh();

    let deleted = fixture.remove_occurrence(&dinner, "20261231T100000Z");
    fixture.upload_and_refresh();

    assert_eq!(deleted, Ok(()));
    let events = fixture.events_on_the_server();
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(events[0].contains("excluded"), "{events:#?}");
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

#[test]
fn a_deletion_of_several_events_goes_on_after_an_uploaded_one() {
    let fixture = Fixture::start();
    let [first, last, kept] = ["First", "Last", "Kept"].map(|title| {
        fixture.create(&CalendarEvent::simple(
            fixture.calendar_id.clone(),
            title,
            "2026-12-30T10:00:00",
            "PT1H",
        ))
    });
    let dinner = fixture.create_offline();
    fixture.upload_and_refresh();
    assert_eq!(fixture.backend.cached_components().len(), 4);

    let gone = Id::from("gone");
    let deleted = fixture.delete_all(&[&first, &dinner, &last, &gone, &kept]);
    fixture.upload_and_refresh();

    // EDS stops at the first event that it does not know.
    assert!(deleted.is_err(), "{deleted:?}");
    let events = fixture.events_on_the_server();
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(events[0].contains("Kept"), "{events:#?}");
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

/// The upload changed an invitation that the server had already.
#[test]
fn a_deletion_with_the_old_uid_keeps_an_event_that_the_server_had_before() {
    let (fixture, dinner) = new_event_that_the_server_has();
    fixture.upload_and_refresh();

    let deleted = fixture.delete(&dinner);
    fixture.upload_and_refresh();

    assert!(deleted.is_err(), "{deleted:?}");
    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

/// The save sent the event, and EDS did not remove its row yet.
#[test]
fn a_new_event_that_the_user_deletes_after_its_upload_stays_deleted() {
    for has_the_server_copy in [false, true] {
        let fixture = Fixture::start();
        let dinner = fixture.create_offline();
        let ical = fixture.cached(dinner.as_str());
        let id = fixture.save_only(&ical, false, false).expect("an id");
        if has_the_server_copy {
            fixture.save_online(&ical.replace("local-1", &id));
        }

        let deleted = fixture.delete(&dinner);

        assert_eq!(deleted, Ok(()));
        let cached = fixture.backend.cached_components();
        assert!(cached.is_empty(), "{cached:?}");
        assert_eq!(fixture.events_on_the_server(), [""; 0]);
    }
}

#[test]
fn a_refused_deletion_of_an_event_during_its_upload_gives_the_error_to_the_client() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    let ical = fixture.cached(dinner.as_str()).replace(BAD, "good");
    fixture.save_offline(&ical, None);
    fixture.save_only(&ical, false, false).expect("an id");
    fixture.refusal.refuse("forbidden", "locked");
    fixture.refusal.refuse_deletes();

    let deleted = fixture.delete(&dinner);

    let reason = deleted.expect_err("the server refuses the deletion");
    assert!(reason.contains("locked"), "{reason}");
    // The event is on the server, so the user sees it again.
    fixture.upload_and_refresh();
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

/// The user imports an event again and deletes this copy before it reaches the server.
#[test]
fn the_deletion_of_a_new_event_keeps_an_earlier_event_with_the_same_uid() {
    let fixture = Fixture::start();
    fixture.create_offline();
    fixture.upload_and_refresh();
    let before = fixture.events_on_the_server();
    assert_eq!(before.len(), 1);

    let dinner = fixture.create_offline();
    let deleted = fixture.delete(&dinner);

    assert_eq!(deleted, Ok(()));
    assert_eq!(fixture.events_on_the_server(), before);
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

#[test]
fn the_deletion_of_one_occurrence_during_the_upload_keeps_the_series() {
    let (fixture, dinner, ical) = new_event_with_an_open_editor();
    fixture.save_offline(&with_line(&ical, "RRULE:FREQ=DAILY;COUNT=5"), None);

    let deleted = thread::scope(|scope| {
        scope.spawn(|| fixture.upload_and_refresh());
        thread::sleep(Duration::from_millis(200));
        fixture.remove_occurrence(&dinner, "20261231T100000Z")
    });
    fixture.upload_and_refresh();

    assert_eq!(deleted, Ok(()));
    let events = fixture.events_on_the_server();
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(events[0].contains("excluded"), "{events:#?}");
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

/// Else EDS stores the server copy, and can do so after the deletion.
#[test]
fn an_upload_of_an_event_that_the_user_deletes_gives_no_server_id() {
    let (fixture, dinner, _) = new_event_with_an_open_editor();
    let ical = fixture.cached(dinner.as_str());

    let (id, deleted) = thread::scope(|scope| {
        let upload = scope.spawn(|| fixture.save_only(&ical, false, false));
        thread::sleep(Duration::from_millis(200));
        let deleted = fixture.delete(&dinner);
        (upload.join().unwrap(), deleted)
    });

    assert_eq!(id, None);
    assert_eq!(deleted, Ok(()));
    assert_eq!(fixture.events_on_the_server(), [""; 0]);
}

/// A new event with the uid of an event that the server has already, as after an offline
/// answer to an invitation. The upload changes the event of the server.
fn new_event_that_the_server_has() -> (Fixture, Id) {
    let fixture = Fixture::start();
    let mut meeting = CalendarEvent::simple(
        fixture.calendar_id.clone(),
        "Dinner",
        "2026-12-30T10:00:00",
        "PT1H",
    );
    meeting.uid = Some("local-1".into());
    fixture.create(&meeting);
    fixture.upload_and_refresh();
    let dinner = fixture.create_offline();
    (fixture, dinner)
}

#[test]
fn the_deletion_during_an_upload_keeps_an_event_that_the_server_had_before() {
    let (fixture, dinner) = new_event_that_the_server_has();
    fixture.refusal.0.lock().unwrap().update_delay = Duration::from_millis(400);

    let deleted = thread::scope(|scope| {
        scope.spawn(|| fixture.upload_and_refresh());
        thread::sleep(Duration::from_millis(200));
        fixture.delete(&dinner)
    });
    fixture.upload_and_refresh();

    assert_eq!(deleted, Ok(()));
    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert_eq!(fixture.backend.cached_components().len(), 1);
    assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);
}

/// The second save finds the text of the first one in the row.
#[test]
fn the_deletion_after_two_saves_keeps_only_an_event_that_the_server_had_before() {
    for had_it_before in [true, false] {
        let (fixture, dinner) = if had_it_before {
            new_event_that_the_server_has()
        } else {
            let fixture = Fixture::start();
            let dinner = fixture.create_offline();
            (fixture, dinner)
        };
        let ical = fixture.cached(dinner.as_str());
        let id = fixture.save_only(&ical, false, false);
        let edited = fixture.save_only(&ical.replace(BAD, "corrected"), true, true);
        assert_eq!(edited, id);

        let deleted = fixture.delete(&dinner);

        assert_eq!(deleted, Ok(()));
        assert_eq!(fixture.server_has(&["corrected"]), had_it_before);
        assert_eq!(fixture.offline_state(&dinner), E_OFFLINE_STATE_UNKNOWN);
    }
}

/// A new event that reached the server, but the answer of the server got lost.
fn new_event_with_a_lost_answer() -> (Fixture, Id) {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    fixture.refusal.lose_create_answers(true);
    fixture.upload_and_refresh();
    fixture.refusal.lose_create_answers(false);
    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert_eq!(
        fixture.offline_state(&dinner),
        E_OFFLINE_STATE_LOCALLY_CREATED
    );
    (fixture, dinner)
}

#[test]
fn a_new_event_with_a_lost_answer_that_the_user_deletes_stays_deleted() {
    for is_down in [false, true] {
        let (fixture, dinner) = new_event_with_a_lost_answer();
        fixture.refusal.be_down(is_down);

        let deleted = fixture.delete(&dinner);

        // EDS drops a refresh while the one that the deletion started still runs.
        fixture.upload_and_refresh();
        fixture.refusal.be_down(false);
        fixture.upload_and_refresh();
        assert_eq!(deleted, Ok(()), "down: {is_down}");
        assert_eq!(fixture.events_on_the_server(), [""; 0], "down: {is_down}");
        let cached = fixture.backend.cached_components();
        assert!(cached.is_empty(), "down: {is_down}: {cached:?}");
    }
}

#[test]
fn a_new_event_that_the_user_deletes_while_its_answer_gets_lost_stays_deleted() {
    let (fixture, dinner, _) = new_event_with_an_open_editor();
    fixture.refusal.lose_create_answers(true);

    let deleted = thread::scope(|scope| {
        scope.spawn(|| fixture.upload_and_refresh());
        thread::sleep(Duration::from_millis(200));
        fixture.delete(&dinner)
    });
    fixture.upload_and_refresh();

    assert_eq!(deleted, Ok(()));
    assert_eq!(fixture.events_on_the_server(), [""; 0]);
    let cached = fixture.backend.cached_components();
    assert!(cached.is_empty(), "{cached:?}");
}

#[test]
fn a_deleted_event_with_a_lost_answer_that_the_user_makes_again_stays() {
    let (fixture, dinner) = new_event_with_a_lost_answer();
    fixture.refusal.be_down(true);
    assert_eq!(fixture.delete(&dinner), Ok(()));
    // The refresh that the deletion started fails.
    fixture.upload_and_refresh();

    fixture.create_offline();
    fixture.refusal.be_down(false);
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

#[test]
fn a_refused_late_deletion_shows_the_event_again_and_tells_the_user_one_time() {
    let (fixture, dinner) = new_event_with_a_lost_answer();
    // The first notice is about the lost answer.
    fixture.notices.lock().unwrap().clear();
    fixture.refusal.refuse("forbidden", "locked");
    fixture.refusal.refuse_deletes();

    assert_eq!(fixture.delete(&dinner), Ok(()));
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_eq!(
        fixture.notices(),
        ["The server did not delete the event “Dinner”: locked"]
    );
    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

/// `UID` has a name of this computer, and `X-JMAP-UID` has the uid on the server.
#[test]
fn a_late_deletion_finds_the_event_by_its_uid_on_the_server_and_keeps_the_others() {
    let fixture = Fixture::start();
    let lunch = fixture.add_event("Lunch");
    let dinner = fixture.create_offline();
    let ical = with_line(
        &fixture.cached(dinner.as_str()),
        "X-JMAP-UID:dinner@example.com",
    );
    fixture.save_offline(&ical, None);
    fixture.refusal.lose_create_answers(true);
    fixture.upload_and_refresh();
    fixture.refusal.lose_create_answers(false);
    assert!(fixture.server_has(&["dinner@example.com", "Dinner"]));

    assert_eq!(fixture.delete(&dinner), Ok(()));
    fixture.upload_and_refresh();

    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert!(fixture.is_on_the_server(&lunch));
}

#[test]
fn a_late_deletion_for_the_old_server_removes_no_event_from_the_new_server() {
    let new = common::Fixture::start();
    let (fixture, dinner) = new_event_with_a_lost_answer();
    let mut meeting =
        CalendarEvent::simple(new.ours.clone(), "Dinner", "2026-12-30T10:00:00", "PT1H");
    meeting.uid = Some("local-1".into());
    new.client()
        .event_create(&new.account_id, &meeting)
        .unwrap();
    let before = events_of(&new);
    fixture.refusal.be_down(true);
    assert_eq!(fixture.delete(&dinner), Ok(()));
    fixture.upload_and_refresh();

    fixture.change_server(&new.server, &new.ours);
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_eq!(events_of(&new), before);
}

#[test]
fn a_deletion_after_a_lost_answer_starts_a_refresh_that_removes_the_event() {
    let (fixture, dinner) = new_event_with_a_lost_answer();

    assert_eq!(fixture.delete(&dinner), Ok(()));

    let is_gone = (0..100).any(|_| {
        thread::sleep(Duration::from_millis(50));
        fixture.events_on_the_server().is_empty()
    });
    assert!(is_gone);
}

/// The process still knows the id of the first event.
#[test]
fn a_late_deletion_finds_the_second_event_with_the_same_uid() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    fixture.upload_and_refresh();
    let id = fixture.backend.cached_components().into_keys().next();
    let id = Id::new(id.expect("the event is in the cache").trim());
    fixture
        .client
        .event_destroy(&fixture.server.account_id(), &id)
        .unwrap();
    fixture.upload_and_refresh();
    fixture.create_offline();
    fixture.refusal.lose_create_answers(true);
    fixture.upload_and_refresh();
    fixture.refusal.lose_create_answers(false);
    assert_eq!(fixture.events_on_the_server().len(), 1);

    assert_eq!(fixture.delete(&dinner), Ok(()));
    fixture.upload_and_refresh();

    assert_eq!(fixture.events_on_the_server(), [""; 0]);
    assert!(fixture.backend.cached_components().is_empty());
}

/// After a restart, only the row knows that a create went out.
#[test]
fn a_new_event_with_a_lost_answer_before_a_restart_stays_deleted() {
    let sent_text = {
        let (before, dinner) = new_event_with_a_lost_answer();
        before.extra(dinner.as_str()).expect("the row has the text")
    };
    let fixture = Fixture::start();
    let mut sent = CalendarEvent::simple(
        fixture.calendar_id.clone(),
        "Dinner",
        "2026-12-30T10:00:00",
        "PT1H",
    );
    sent.uid = Some("local-1".into());
    fixture.create(&sent);
    let dinner = fixture.create_offline();
    let ical = fixture.cached(dinner.as_str());
    fixture.save_offline(&ical, Some(&sent_text));

    assert_eq!(fixture.delete(&dinner), Ok(()));
    fixture.upload_and_refresh();

    assert_eq!(fixture.events_on_the_server(), [""; 0]);
    assert!(fixture.backend.cached_components().is_empty());
}

#[test]
fn a_deleted_event_does_not_show_again_while_the_server_cannot_remove_it() {
    let (fixture, dinner) = new_event_with_a_lost_answer();
    fixture.refusal.refuse("serverUnavailable", "");
    fixture.refusal.refuse_deletes();
    fixture.refusal.be_unavailable();

    assert_eq!(fixture.delete(&dinner), Ok(()));
    fixture.upload_and_refresh();

    let cached = fixture.backend.cached_components();
    assert!(cached.is_empty(), "{cached:?}");
    assert_eq!(fixture.events_on_the_server().len(), 1);
    *fixture.refusal.0.lock().unwrap() = Refused::default();
    fixture.upload_and_refresh();
    assert_eq!(fixture.events_on_the_server(), [""; 0]);
}

/// A push refresh uploads nothing, so it shows the server copy beside the new event.
#[test]
fn the_deletion_of_a_new_event_keeps_the_server_copy_that_the_user_sees() {
    let (fixture, dinner) = new_event_with_a_lost_answer();
    fixture.backend.refresh();
    assert_eq!(fixture.backend.cached_components().len(), 2);

    assert_eq!(fixture.delete(&dinner), Ok(()));
    fixture.upload_and_refresh();

    assert_eq!(fixture.events_on_the_server().len(), 1);
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

#[test]
fn a_late_deletion_that_always_fails_does_not_stop_each_refresh() {
    type Fault = fn(&mut Refused);
    let faults: [(&str, usize, Fault); 4] = [
        ("unsupportedFilter", 1, |server| {
            server.search_error = Some("unsupportedFilter")
        }),
        ("invalidArguments", 1, |server| {
            server.search_error = Some("invalidArguments")
        }),
        ("500", 3, |server| server.search_status = Some(500)),
        ("serverFail", 3, |server| {
            server.error = Some(("serverFail", "internal error"));
            server.deletes = true;
        }),
    ];
    for (case, refreshes, fault) in faults {
        let (fixture, dinner) = new_event_with_a_lost_answer();
        fixture.refusal.be_down(true);
        assert_eq!(fixture.delete(&dinner), Ok(()));
        fixture.upload_and_refresh();
        fixture.refusal.be_down(false);
        fault(&mut fixture.refusal.0.lock().unwrap());
        fixture.add_event("Lunch");

        for refresh in 1..=refreshes + 1 {
            fixture.upload_and_refresh();
            let shown = fixture.backend.cached_components().len();
            let expected = if refresh < refreshes { 0 } else { 2 };
            assert_eq!(shown, expected, "{case}, refresh {refresh}");
        }

        let mut notices = fixture.notices();
        notices.retain(|notice| notice.starts_with("The server did not delete"));
        assert_eq!(notices.len(), 1, "{case}: {notices:?}");
    }
}

/// The server can come back, so these failures do not end the removal.
#[test]
fn a_late_deletion_waits_as_long_as_the_server_is_unavailable() {
    type Fault = fn(&mut Refused);
    let faults: [(&str, Fault); 3] = [
        ("503", |server| server.search_status = Some(503)),
        ("429", |server| server.search_status = Some(429)),
        ("serverUnavailable", |server| {
            server.search_error = Some("serverUnavailable")
        }),
    ];
    for (case, fault) in faults {
        let (fixture, dinner) = new_event_with_a_lost_answer();
        fault(&mut fixture.refusal.0.lock().unwrap());
        assert_eq!(fixture.delete(&dinner), Ok(()));

        for _ in 0..5 {
            fixture.upload_and_refresh();
        }

        assert_eq!(fixture.backend.cached_components().len(), 0, "{case}");
        *fixture.refusal.0.lock().unwrap() = Refused::default();
        fixture.upload_and_refresh();
        assert_eq!(fixture.events_on_the_server(), [""; 0], "{case}");
    }
}

/// The server refused the create, so an event with this uid is of another client.
#[test]
fn the_deletion_after_a_refused_create_keeps_the_event_of_another_client() {
    let fixture = Fixture::start();
    let dinner = fixture.create_offline();
    fixture.refusal.refuse("invalidProperties", "locked");
    fixture.upload_and_refresh();
    fixture.refusal.accept();
    let mut meeting = CalendarEvent::simple(
        fixture.calendar_id.clone(),
        "Dinner",
        "2026-12-30T10:00:00",
        "PT1H",
    );
    meeting.uid = Some("local-1".into());
    fixture.create(&meeting);
    let ical = fixture.cached(dinner.as_str());
    let id = fixture.save_only(&ical, false, false);
    assert!(id.is_some());

    let deleted = fixture.delete(&dinner);

    assert_eq!(deleted, Ok(()));
    assert_eq!(fixture.events_on_the_server().len(), 1);
}
