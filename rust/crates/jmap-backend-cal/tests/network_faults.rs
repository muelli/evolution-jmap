// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic network fault tests for the JMAP calendar backend.
//!
//! Covers event create, change, delete, multi-calendar membership and moves,
//! single-occurrence edits and deletions, alarm dismissals, invitation replies
//! (accept and decline), `Calendar/set` colour, and reordered refresh races.

mod common;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use common::live::LiveCalBackend;
use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS, E_CAL_OPERATION_FLAG_NONE,
    E_OFFLINE_STATE_LOCALLY_CREATED, E_OFFLINE_STATE_LOCALLY_DELETED,
    E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY, EBackend, ECalBackend,
    ECalBackendSync, ECalComponent, ECalMetaBackend, ECalOperationFlags, EOfflineState,
    ESourceSelectable, I_CAL_VEVENT_COMPONENT, e_backend_set_online, e_cache_get_offline_state,
    e_cal_backend_schedule_custom_operation, e_cal_backend_set_writable,
    e_cal_backend_sync_modify_objects, e_cal_cache_get_component, e_cal_cache_get_component_extra,
    e_cal_cache_new, e_cal_cache_put_component, e_cal_cache_remove_component,
    e_cal_component_get_alarm_uids, e_cal_component_new_from_string,
    e_cal_meta_backend_refresh_sync, e_cal_meta_backend_schedule_refresh,
    e_cal_meta_backend_set_cache, e_cal_meta_backend_set_connected_writable,
    e_cal_meta_backend_set_ever_connected, e_source_authentication_set_host,
    e_source_authentication_set_port, e_source_get_extension, e_source_security_set_secure,
    e_source_selectable_set_color, e_util_free_nullable_object_slist,
};
use gio_sys::GCancellable;
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_idle_add, g_slist_free,
    g_slist_free_full, g_slist_prepend, gboolean, gchar, gpointer,
};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use jmap_test_support::{Fault, FaultHandle, FaultTransport, GATE_TIMEOUT};
use serde_json::{Value, json};

const OLGA: &str = "mailto:olga@example.com";
const VERA: &str = "mailto:vera@example.com";
const GUS: &str = "mailto:gus@example.com";
const START: &str = "2026-11-02T09:00:00";
const OVERRIDE_LOCAL: &str = "2026-11-09T09:00:00";
const OVERRIDE_RID: &str = "20261109T090000Z";
const ALERT_KEY: &str = "r1";

unsafe extern "C" fn send_done(user_data: gpointer) -> gboolean {
    // SAFETY: `user_data` is the boxed sender moved from `tell_the_test`.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
    GFALSE
}

unsafe extern "C" fn tell_the_test(
    _backend: *mut ECalBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // SAFETY: `user_data` moves into `send_done`, which frees it once.
    unsafe { g_idle_add(Some(send_done), user_data) };
}

struct Fixture {
    server: MockServer,
    other: Client,
    calendar_id: Id,
    backend: LiveCalBackend,
    faults: FaultHandle,
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder()
            .without_event_source()
            .itip_writer(jmap_ical::scheduling_ical)
            .start();
        let calendar_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_participant_identity("Olga", OLGA, true);
            account.seed_calendar("Personal", true)
        });
        let backend = LiveCalBackend::new(&server, &calendar_id);
        let transport = FaultTransport::new();
        let faults = transport.handle();
        let client = Client::builder()
            .transport(transport)
            .max_rate_limit_retries(3)
            .max_retry_after(Duration::from_millis(5))
            .connect(server.origin(), Credentials::none())
            .expect("client connect");
        let sync = CalSync::new(client, server.account_id(), calendar_id.clone())
            .with_server_scheduling(true);
        // SAFETY: live `JmapCalBackend`.
        unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
        let fixture = Self {
            other: Client::connect(server.origin(), Credentials::none()).expect("other client"),
            server,
            calendar_id,
            backend,
            faults,
        };
        fixture.upload_and_refresh();
        fixture
    }

    fn seed_event(&self, event: CalendarEvent) -> Id {
        self.other
            .event_create(&self.server.account_id(), &event)
            .expect("seed event")
            .id
            .expect("event id")
    }

    fn server_events(&self) -> Vec<CalendarEvent> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&self.server.account_id())
            .unwrap()
            .calendar_events
            .iter()
            .map(|(_, ev)| ev.clone())
            .collect()
    }

    fn outbox(&self) -> Vec<(String, String, Option<String>)> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let mut out: Vec<_> = state
            .account(&self.server.account_id())
            .unwrap()
            .scheduling_outbox
            .iter()
            .map(|m| {
                (
                    m.method.clone(),
                    m.recipient.clone(),
                    m.recurrence_id.clone(),
                )
            })
            .collect();
        out.sort();
        out
    }

    fn clear_outbox(&self) {
        self.server
            .with_account_mut(self.server.account_id(), |account| {
                account.scheduling_outbox.clear();
            });
    }

    fn server_event_sets(&self) -> usize {
        self.server
            .method_calls()
            .iter()
            .filter(|m| m.as_str() == "CalendarEvent/set")
            .count()
    }

    fn cached_extra(&self, uid: &str) -> Option<String> {
        let c_uid = CString::new(uid).unwrap();
        let mut extra: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live cache and writable out-parameters.
        let ok = unsafe {
            e_cal_cache_get_component_extra(
                self.backend.cache,
                c_uid.as_ptr(),
                ptr::null(),
                &mut extra,
                ptr::null_mut(),
                &mut error,
            )
        };
        if !error.is_null() {
            unsafe { g_error_free(error) };
        }
        if ok == GFALSE || extra.is_null() {
            return None;
        }
        let val = unsafe { read_string(extra) };
        unsafe { g_free(extra.cast()) };
        val
    }

    fn save_offline(&self, ical: &str, extra: Option<&str>) {
        let c_ical = CString::new(ical).unwrap();
        let comp = unsafe { e_cal_component_new_from_string(c_ical.as_ptr()) };
        assert!(!comp.is_null(), "invalid component:\n{ical}");
        let c_extra = extra.map(|e| CString::new(e).unwrap());
        // SAFETY: live cache and owned component.
        let ok = unsafe {
            let ok = e_cal_cache_put_component(
                self.backend.cache,
                comp,
                c_extra.as_ref().map_or(ptr::null(), |e| e.as_ptr()),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            g_object_unref(comp.cast());
            ok
        };
        assert_eq!(ok, GTRUE);
    }

    fn delete_offline(&self, uid: &str) {
        let c_uid = CString::new(uid).unwrap();
        // SAFETY: live cache and valid C string.
        let ok = unsafe {
            e_cal_cache_remove_component(
                self.backend.cache,
                c_uid.as_ptr(),
                ptr::null(),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(ok, GTRUE);
    }

    fn offline_state(&self, uid: &str) -> EOfflineState {
        let c_uid = CString::new(uid).unwrap();
        // SAFETY: live cache and valid C string.
        unsafe {
            e_cache_get_offline_state(
                self.backend.cache.cast(),
                c_uid.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        }
    }

    fn upload_and_refresh(&self) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        // SAFETY: live backend; sentinel frees the boxed sender once.
        unsafe {
            e_cal_meta_backend_schedule_refresh(self.backend.raw);
            e_cal_backend_schedule_custom_operation(
                self.backend.raw.cast(),
                ptr::null_mut(),
                Some(tell_the_test),
                Box::into_raw(Box::new(done_tx)).cast(),
                None,
            );
        }
        done_rx
            .recv_timeout(GATE_TIMEOUT)
            .expect("upload and refresh finished");
    }

    fn modify_event_online(
        &self,
        ical: &str,
        mod_type: eds_sys::ECalObjModType,
    ) -> Result<(), String> {
        let c_ical = CString::new(ical).unwrap();
        let objects =
            unsafe { g_slist_prepend(ptr::null_mut(), c_ical.as_ptr().cast_mut().cast()) };
        let mut old_comps: *mut GSList = ptr::null_mut();
        let mut new_comps: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        unsafe {
            e_cal_backend_sync_modify_objects(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                objects,
                mod_type,
                E_CAL_OPERATION_FLAG_NONE,
                &mut old_comps,
                &mut new_comps,
                &mut error,
            );
            g_slist_free(objects);
            e_util_free_nullable_object_slist(old_comps);
            e_util_free_nullable_object_slist(new_comps);
        }
        if error.is_null() {
            Ok(())
        } else {
            let msg = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            Err(msg)
        }
    }

    fn receive_objects(&self, calobj: &str, opflags: ECalOperationFlags) -> Result<(), String> {
        let gtype = register_static::<JmapCalBackend>();
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class
            .parent_class
            .parent_class
            .receive_objects_sync
            .expect("receive_objects_sync");
        let c_calobj = CString::new(calobj).unwrap();
        let mut error: *mut GError = ptr::null_mut();
        unsafe {
            vfunc(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                c_calobj.as_ptr(),
                opflags,
                &mut error,
            );
        }
        if error.is_null() {
            Ok(())
        } else {
            let msg = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            Err(msg)
        }
    }

    fn discard_alarm(&self, uid: &str, rid: Option<&str>, auid: &str) -> Result<(), String> {
        let gtype = register_static::<JmapCalBackend>();
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class
            .parent_class
            .parent_class
            .discard_alarm_sync
            .expect("discard_alarm_sync");
        let c_uid = CString::new(uid).unwrap();
        let c_rid = rid.map(|s| CString::new(s).unwrap());
        let c_auid = CString::new(auid).unwrap();
        let mut error: *mut GError = ptr::null_mut();
        unsafe {
            vfunc(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                c_uid.as_ptr(),
                c_rid.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                c_auid.as_ptr(),
                E_CAL_OPERATION_FLAG_NONE,
                &mut error,
            );
        }
        if error.is_null() {
            Ok(())
        } else {
            let msg = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            Err(msg)
        }
    }

    fn first_alarm_uid(&self, uid: &str) -> String {
        let c_uid = CString::new(uid).unwrap();
        let mut comp: *mut ECalComponent = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_cal_cache_get_component(
                self.backend.cache,
                c_uid.as_ptr(),
                ptr::null(),
                &mut comp,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert!(error.is_null());
        assert_ne!(ok, GFALSE);
        unsafe {
            let uids = e_cal_component_get_alarm_uids(comp);
            let first = read_string((*uids).data.cast::<gchar>()).expect("alarm uid");
            g_slist_free_full(uids, Some(g_free));
            g_object_unref(comp.cast());
            first
        }
    }
}

fn organized_meeting(calendar_id: &Id, uid: &str, title: &str) -> CalendarEvent {
    let mut ev = CalendarEvent::simple(calendar_id.clone(), title, START, "PT30M");
    ev.uid = Some(uid.to_owned());
    ev.organizer_calendar_address = Some(OLGA.to_owned());
    ev.participants = Some(
        [
            (
                "olga".to_owned(),
                json!({"@type": "Participant", "calendarAddress": OLGA,
                       "roles": {"owner": true, "attendee": true},
                       "participationStatus": "accepted"}),
            ),
            (
                "gus".to_owned(),
                json!({"@type": "Participant", "calendarAddress": GUS,
                       "roles": {"attendee": true},
                       "participationStatus": "needs-action"}),
            ),
        ]
        .into(),
    );
    ev
}

#[test]
fn event_create_recovers_across_lost_request_lost_response_duplicate_and_proxy_faults() {
    let f = Fixture::start();
    let ical1 = format!(
        "BEGIN:VEVENT\r\nUID:create-f1-f6@example.com\r\nDTSTART:20261110T090000Z\r\n\
         DTEND:20261110T100000Z\r\nSUMMARY:Launch\r\nORGANIZER:{OLGA}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:{GUS}\r\nEND:VEVENT\r\n"
    );
    f.save_offline(&ical1, None);
    assert_eq!(
        f.offline_state("create-f1-f6@example.com"),
        E_OFFLINE_STATE_LOCALLY_CREATED
    );

    f.faults.on_next("CalendarEvent/set", Fault::DropRequest);
    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 0);
    assert!(f.outbox().is_empty());

    f.faults.on_next(
        "CalendarEvent/set",
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 0);
    assert!(f.outbox().is_empty());

    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 1);
    assert_eq!(
        f.outbox(),
        vec![("REQUEST".to_owned(), GUS.to_owned(), None)]
    );

    // Lost response on offline create: retry finds existing uid via holding()
    // and sends no second CalendarEvent/set or second REQUEST.
    f.clear_outbox();
    let ical2 = format!(
        "BEGIN:VEVENT\r\nUID:create-f2@example.com\r\nDTSTART:20261111T090000Z\r\n\
         DTEND:20261111T100000Z\r\nSUMMARY:Launch F2\r\nORGANIZER:{OLGA}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:{GUS}\r\nEND:VEVENT\r\n"
    );
    f.save_offline(&ical2, None);
    let sets_before = f.server_event_sets();
    f.faults.on_next("CalendarEvent/set", Fault::DropResponse);
    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 2);
    assert_eq!(f.server_event_sets(), sets_before + 1);

    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 2);
    assert_eq!(f.server_event_sets(), sets_before + 1);
    assert_eq!(
        f.outbox(),
        vec![("REQUEST".to_owned(), GUS.to_owned(), None)]
    );

    // Duplicate request on offline create: server rejects duplicate uid on Call 2,
    // and the next refresh converges via holding() with one event and one REQUEST.
    f.clear_outbox();
    let ical3 = format!(
        "BEGIN:VEVENT\r\nUID:create-f3@example.com\r\nDTSTART:20261112T090000Z\r\n\
         DTEND:20261112T100000Z\r\nSUMMARY:Launch F3\r\nORGANIZER:{OLGA}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:{GUS}\r\nEND:VEVENT\r\n"
    );
    f.save_offline(&ical3, None);
    f.faults
        .on_next("CalendarEvent/set", Fault::DuplicateRequest);
    f.upload_and_refresh();
    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 3);
    assert_eq!(f.backend.cached_components().len(), 3);
    assert_eq!(
        f.outbox(),
        vec![("REQUEST".to_owned(), GUS.to_owned(), None)]
    );
}

#[test]
fn event_change_recovers_across_lost_request_lost_response_duplicate_and_proxy_faults() {
    let f = Fixture::start();
    let id = f.seed_event(organized_meeting(
        &f.calendar_id,
        "chg@example.com",
        "Standup",
    ));
    f.upload_and_refresh();
    f.clear_outbox();

    let v1 = f.backend.cached_component_ical(id.as_str());
    let extra1 = f.cached_extra(id.as_str());
    let v2 = v1.replace("SUMMARY:Standup", "SUMMARY:Standup v2");
    f.save_offline(&v2, extra1.as_deref());
    f.faults.on_next("CalendarEvent/set", Fault::DropRequest);
    f.upload_and_refresh();
    assert_eq!(
        f.offline_state(id.as_str()),
        E_OFFLINE_STATE_LOCALLY_MODIFIED
    );
    assert!(f.outbox().is_empty());

    f.faults.on_next(
        "CalendarEvent/set",
        Fault::ProxyHtmlError {
            status: 502,
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert_eq!(
        f.offline_state(id.as_str()),
        E_OFFLINE_STATE_LOCALLY_MODIFIED
    );

    f.upload_and_refresh();
    assert_eq!(f.offline_state(id.as_str()), E_OFFLINE_STATE_SYNCED);
    assert_eq!(f.outbox().len(), 1);

    // Lost response on offline change.
    f.clear_outbox();
    let v2_cached = f.backend.cached_component_ical(id.as_str());
    let extra2 = f.cached_extra(id.as_str());
    let v3 = v2_cached.replace("SUMMARY:Standup v2", "SUMMARY:Standup v3");
    f.save_offline(&v3, extra2.as_deref());
    let sets_before = f.server_event_sets();
    f.faults.on_next("CalendarEvent/set", Fault::DropResponse);
    f.upload_and_refresh();
    f.upload_and_refresh();
    assert_eq!(f.offline_state(id.as_str()), E_OFFLINE_STATE_SYNCED);
    assert_eq!(f.server_event_sets(), sets_before + 1);
    assert_eq!(f.outbox().len(), 1);

    // Duplicate request on online edit.
    f.clear_outbox();
    let v3_cached = f.backend.cached_component_ical(id.as_str());
    let v4 = v3_cached.replace("SUMMARY:Standup v3", "SUMMARY:Standup v4");
    f.faults
        .on_next("CalendarEvent/set", Fault::DuplicateRequest);
    f.modify_event_online(&v4, E_CAL_OBJ_MOD_ALL)
        .expect("duplicate event update recovers via stateMismatch");
    f.upload_and_refresh();
    assert!(
        f.backend
            .cached_component_ical(id.as_str())
            .contains("SUMMARY:Standup v4")
    );
    assert_eq!(f.outbox().len(), 1);
}

#[test]
fn event_delete_and_move_recover_across_network_faults() {
    let f = Fixture::start();
    let other_cal = f.server.with_account_mut(f.server.account_id(), |account| {
        account.seed_calendar("Work", true)
    });
    let id1 = f.seed_event(organized_meeting(
        &f.calendar_id,
        "del1@example.com",
        "Del 1",
    ));
    let id2 = f.seed_event(organized_meeting(
        &f.calendar_id,
        "del2@example.com",
        "Del 2",
    ));
    let mut shared = organized_meeting(&f.calendar_id, "shared@example.com", "Shared");
    shared.calendar_ids = Some(BTreeMap::from([
        (f.calendar_id.clone(), true),
        (other_cal.clone(), true),
    ]));
    let id_shared = f.seed_event(shared);
    let id_moved = f.seed_event(CalendarEvent::simple(
        f.calendar_id.clone(),
        "Moved",
        START,
        "PT30M",
    ));
    f.upload_and_refresh();
    f.clear_outbox();

    // Lost request then lost response on offline delete of id1.
    f.delete_offline(id1.as_str());
    f.faults.on_next("CalendarEvent/set", Fault::DropRequest);
    f.upload_and_refresh();
    assert_eq!(
        f.offline_state(id1.as_str()),
        E_OFFLINE_STATE_LOCALLY_DELETED
    );
    assert!(f.outbox().is_empty());

    f.faults.on_next("CalendarEvent/set", Fault::DropResponse);
    f.upload_and_refresh();
    f.upload_and_refresh();
    assert!(f.backend.try_cached_component_ical(id1.as_str()).is_none());
    assert_eq!(
        f.outbox(),
        vec![("CANCEL".to_owned(), GUS.to_owned(), None)]
    );

    // Duplicate request on offline delete of id2.
    f.clear_outbox();
    f.delete_offline(id2.as_str());
    f.faults
        .on_next("CalendarEvent/set", Fault::DuplicateRequest);
    f.upload_and_refresh();
    assert!(f.backend.try_cached_component_ical(id2.as_str()).is_none());
    assert_eq!(
        f.outbox(),
        vec![("CANCEL".to_owned(), GUS.to_owned(), None)]
    );

    // Multi-calendar delete lost response keeps other calendar with zero CANCEL.
    f.clear_outbox();
    f.delete_offline(id_shared.as_str());
    f.faults.on_next("CalendarEvent/set", Fault::DropResponse);
    f.upload_and_refresh();
    f.upload_and_refresh();
    assert!(
        f.backend
            .try_cached_component_ical(id_shared.as_str())
            .is_none()
    );
    assert!(f.outbox().is_empty());
    let shared_on_server = f
        .server_events()
        .into_iter()
        .find(|e| e.id.as_ref() == Some(&id_shared))
        .expect("shared event stays in Work");
    assert_eq!(
        shared_on_server.calendar_ids.as_ref(),
        Some(&BTreeMap::from([(other_cal.clone(), true)]))
    );

    // Server-side move out of Personal recovers after lost changes and 504 on get.
    f.other
        .event_update(
            &f.server.account_id(),
            &id_moved,
            json!({"calendarIds": { other_cal.as_str(): true }}),
        )
        .expect("move event");
    f.faults
        .on_next("CalendarEvent/changes", Fault::DropRequest);
    f.upload_and_refresh();
    assert!(
        f.backend
            .try_cached_component_ical(id_moved.as_str())
            .is_some()
    );
    f.faults.on_next(
        "CalendarEvent/get",
        Fault::ProxyHtmlError {
            status: 504,
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert!(
        f.backend
            .try_cached_component_ical(id_moved.as_str())
            .is_some()
    );
    f.upload_and_refresh();
    assert!(
        f.backend
            .try_cached_component_ical(id_moved.as_str())
            .is_none()
    );
}

#[test]
fn single_occurrence_edit_and_exclusion_recover_with_one_scheduling_message() {
    let f = Fixture::start();
    let mut series = CalendarEvent::simple(f.calendar_id.clone(), "Weekly", START, "PT30M")
        .with_recurrence_rule(RecurrenceRule::new("weekly"));
    series.uid = Some("occ-edit@example.com".to_owned());
    series.organizer_calendar_address = Some(OLGA.to_owned());
    series.participants = Some(
        [
            (
                "olga".to_owned(),
                json!({"@type": "Participant", "calendarAddress": OLGA,
                       "roles": {"owner": true, "attendee": true}}),
            ),
            (
                "gus".to_owned(),
                json!({"@type": "Participant", "calendarAddress": GUS,
                       "roles": {"attendee": true}}),
            ),
        ]
        .into(),
    );
    series.recurrence_overrides = Some(BTreeMap::from([(
        OVERRIDE_LOCAL.to_owned(),
        json!({"title": "Weekly (detached)"}),
    )]));
    let id = f.seed_event(series);
    f.upload_and_refresh();
    f.clear_outbox();

    // Edit one occurrence with DuplicateRequest.
    let detached_ical = format!(
        "BEGIN:VEVENT\r\nUID:{}\r\nRECURRENCE-ID:{OVERRIDE_RID}\r\n\
         DTSTART:{OVERRIDE_RID}\r\nDTEND:20261109T093000Z\r\n\
         SUMMARY:Weekly (moved room)\r\nORGANIZER:{OLGA}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:{GUS}\r\nEND:VEVENT\r\n",
        id.as_str()
    );
    f.faults
        .on_next("CalendarEvent/set", Fault::DuplicateRequest);
    f.modify_event_online(&detached_ical, E_CAL_OBJ_MOD_THIS)
        .expect("duplicate single-occurrence edit recovers");
    f.upload_and_refresh();

    let ev = &f.server_events()[0];
    assert_eq!(
        ev.recurrence_overrides
            .as_ref()
            .and_then(|o| o.get(OVERRIDE_LOCAL))
            .and_then(|v| v.get("title"))
            .and_then(Value::as_str),
        Some("Weekly (moved room)")
    );
    assert_eq!(f.outbox().len(), 1);

    // Exclude one occurrence offline (EXDATE) with lost response + retry:
    // sends exactly one scoped CANCEL.
    f.clear_outbox();
    let master = f.backend.cached_component_ical(id.as_str());
    let extra = f.cached_extra(id.as_str());
    let with_exdate = master.replace("END:VEVENT", "EXDATE:20261116T090000Z\r\nEND:VEVENT");
    f.save_offline(&with_exdate, extra.as_deref());
    let sets_before = f.server_event_sets();
    f.faults.on_next("CalendarEvent/set", Fault::DropResponse);
    f.upload_and_refresh();
    f.upload_and_refresh();
    assert_eq!(f.offline_state(id.as_str()), E_OFFLINE_STATE_SYNCED);
    assert_eq!(f.server_event_sets(), sets_before + 1);
    assert_eq!(
        f.outbox(),
        vec![(
            "CANCEL".to_owned(),
            GUS.to_owned(),
            Some("2026-11-16T09:00:00".to_owned())
        )]
    );
}

#[test]
fn discard_alarm_never_sends_scheduling_mail_and_recovers_across_faults() {
    let f = Fixture::start();
    let mut ev = organized_meeting(&f.calendar_id, "alarm@example.com", "Reminder Test");
    ev.alerts = Some(
        [(
            ALERT_KEY.to_owned(),
            json!({
                "@type": "Alert",
                "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
                "action": "display",
            }),
        )]
        .into(),
    );
    let id = f.seed_event(ev);
    f.upload_and_refresh();
    f.clear_outbox();

    let auid = f.first_alarm_uid(id.as_str());

    f.faults.on_next("CalendarEvent/set", Fault::DropRequest);
    assert!(f.discard_alarm(id.as_str(), None, &auid).is_err());
    assert!(f.outbox().is_empty());

    f.faults.on_next(
        "CalendarEvent/set",
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    );
    assert!(f.discard_alarm(id.as_str(), None, &auid).is_err());
    assert!(f.outbox().is_empty());

    f.faults.on_next("CalendarEvent/set", Fault::DropResponse);
    assert!(f.discard_alarm(id.as_str(), None, &auid).is_err());
    f.upload_and_refresh();
    let server_ack = f.server_events()[0]
        .alerts
        .as_ref()
        .and_then(|a| a.get(ALERT_KEY))
        .and_then(|a| a.get("acknowledged"))
        .is_some();
    assert!(server_ack);
    assert!(
        f.backend
            .cached_component_ical(id.as_str())
            .contains("ACKNOWLEDGED:")
    );
    assert!(f.outbox().is_empty());

    let mut ev2 = organized_meeting(&f.calendar_id, "alarm2@example.com", "Reminder F3");
    ev2.alerts = Some(
        [(
            ALERT_KEY.to_owned(),
            json!({
                "@type": "Alert",
                "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
                "action": "display",
            }),
        )]
        .into(),
    );
    let id2 = f.seed_event(ev2);
    f.upload_and_refresh();
    f.clear_outbox();
    let auid2 = f.first_alarm_uid(id2.as_str());
    f.faults
        .on_next("CalendarEvent/set", Fault::DuplicateRequest);
    f.discard_alarm(id2.as_str(), None, &auid2)
        .expect("duplicate discard_alarm recovers via stateMismatch");
    assert!(f.outbox().is_empty());
}

#[test]
fn accept_invitation_lost_response_and_retry_sends_one_set_and_one_reply() {
    let f = Fixture::start();
    let invite = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:accept-f2@example.com\r\n\
         DTSTAMP:20261101T080000Z\r\nDTSTART:20261110T090000Z\r\nDTEND:20261110T100000Z\r\n\
         SUMMARY:Review\r\nORGANIZER:{VERA}\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:{OLGA}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );

    let sets_before = f.server_event_sets();
    f.faults.on_next("CalendarEvent/set", Fault::DropResponse);
    assert!(
        f.receive_objects(&invite, E_CAL_OPERATION_FLAG_NONE)
            .is_err()
    );
    assert_eq!(f.server_events().len(), 1);
    assert_eq!(f.server_event_sets(), sets_before + 1);
    assert_eq!(
        f.outbox(),
        vec![("REPLY".to_owned(), VERA.to_owned(), None)]
    );

    f.receive_objects(&invite, E_CAL_OPERATION_FLAG_NONE)
        .expect("retry accept succeeds");
    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 1);
    assert_eq!(f.backend.cached_components().len(), 1);
    assert_eq!(f.server_event_sets(), sets_before + 1);
    assert_eq!(
        f.outbox(),
        vec![("REPLY".to_owned(), VERA.to_owned(), None)]
    );
}

#[test]
fn decline_invitation_cleans_up_temporary_event_on_next_refresh_after_destroy_fault() {
    let f = Fixture::start();
    let decline = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:decline-f1-cleanup@example.com\r\n\
         DTSTAMP:20261101T080000Z\r\nDTSTART:20261110T090000Z\r\nDTEND:20261110T100000Z\r\n\
         SUMMARY:Declined Meeting\r\nORGANIZER:{VERA}\r\n\
         ATTENDEE;PARTSTAT=DECLINED:{OLGA}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );

    // Call 1 creates the temporary declined event and sends the REPLY; Call 2
    // is the cleanup destroy, which fails transiently.
    f.faults.on_call("CalendarEvent/set", 2, Fault::DropRequest);
    let result =
        unsafe { (*f.backend.raw.cast::<JmapCalBackend>()).answer_declined(&decline, false) };
    assert!(result.is_err(), "cleanup destroy must report failure");
    assert_eq!(
        f.outbox(),
        vec![("REPLY".to_owned(), VERA.to_owned(), None)],
        "the organizer received one DECLINED reply"
    );
    assert_eq!(f.server_events().len(), 1, "temporary event left on server");

    // Next normal refresh removes the temporary event before fetching changes
    // so the declined meeting never appears in the user's calendar.
    f.upload_and_refresh();
    assert!(
        f.server_events().is_empty(),
        "next refresh must remove the temporary declined event from the server"
    );
    assert!(
        f.backend.cached_components().is_empty(),
        "declined meeting must not appear in the calendar after refresh"
    );
    assert_eq!(
        f.outbox(),
        vec![("REPLY".to_owned(), VERA.to_owned(), None)],
        "cleanup removal must not send another reply"
    );
}

fn invitation(uid: &str, status: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:{uid}\r\n\
         DTSTAMP:20261101T080000Z\r\nDTSTART:20261110T090000Z\r\nDTEND:20261110T100000Z\r\n\
         SUMMARY:Review\r\nORGANIZER:{VERA}\r\n\
         ATTENDEE;PARTSTAT={status}:{OLGA}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// A declined invitation whose temporary event stays on the server.
fn decline_with_a_failed_cleanup(f: &Fixture, uid: &str) {
    f.faults.on_call("CalendarEvent/set", 2, Fault::DropRequest);
    // SAFETY: a live instance of `JmapCalBackend`.
    let result = unsafe {
        (*f.backend.raw.cast::<JmapCalBackend>())
            .answer_declined(&invitation(uid, "DECLINED"), false)
    };
    assert!(result.is_err(), "the cleanup must fail");
    assert_eq!(f.server_events().len(), 1);
}

#[test]
fn a_meeting_that_the_user_accepts_after_a_failed_decline_stays() {
    let f = Fixture::start();
    decline_with_a_failed_cleanup(&f, "mind-changed@example.com");

    f.receive_objects(
        &invitation("mind-changed@example.com", "ACCEPTED"),
        E_CAL_OPERATION_FLAG_NONE,
    )
    .expect("accept");
    f.upload_and_refresh();

    assert_eq!(f.server_events().len(), 1, "the accepted meeting is gone");
    assert_eq!(f.backend.cached_components().len(), 1);
}

/// A weekly series as [`invitation`], which the user declined and the server still has.
fn decline_a_series_with_a_failed_cleanup(f: &Fixture, uid: &str) {
    let series = invitation(uid, "DECLINED").replace("SUMMARY:", "RRULE:FREQ=WEEKLY\r\nSUMMARY:");
    f.faults.on_call("CalendarEvent/set", 2, Fault::DropRequest);
    // SAFETY: a live instance of `JmapCalBackend`.
    let result =
        unsafe { (*f.backend.raw.cast::<JmapCalBackend>()).answer_declined(&series, false) };
    assert!(result.is_err(), "the cleanup must fail");
    assert_eq!(f.server_events().len(), 1);
}

/// The second occurrence of the weekly series, which the user accepts.
fn accepted_occurrence(uid: &str) -> String {
    invitation(uid, "ACCEPTED")
        .replace("20261110T", "20261117T")
        .replace("SUMMARY:", "RECURRENCE-ID:20261117T090000Z\r\nSUMMARY:")
}

#[test]
fn an_occurrence_that_another_client_accepts_keeps_a_declined_series() {
    let f = Fixture::start();
    let uid = "one-elsewhere@example.com";
    decline_a_series_with_a_failed_cleanup(&f, uid);

    let client = Client::connect(f.server.origin(), Credentials::none()).expect("client");
    CalSync::new(client, f.server.account_id(), f.calendar_id.clone())
        .with_server_scheduling(true)
        .answer_occurrences(&accepted_occurrence(uid))
        .expect("accept one occurrence");
    f.upload_and_refresh();

    assert_eq!(
        f.server_events().len(),
        1,
        "the accepted occurrence is gone"
    );
    assert_eq!(f.backend.cached_components().len(), 2);
}

#[test]
fn an_occurrence_that_the_user_accepts_keeps_a_declined_series() {
    let f = Fixture::start();
    let uid = "one-here@example.com";
    decline_a_series_with_a_failed_cleanup(&f, uid);
    f.faults.on_next("CalendarEvent/set", Fault::DropRequest);
    f.upload_and_refresh();

    f.receive_objects(&accepted_occurrence(uid), E_CAL_OPERATION_FLAG_NONE)
        .expect("accept one occurrence");
    f.upload_and_refresh();

    assert_eq!(
        f.server_events().len(),
        1,
        "the accepted occurrence is gone"
    );
}

#[test]
fn a_cleanup_that_fails_again_does_not_stop_the_refresh() {
    let f = Fixture::start();
    decline_with_a_failed_cleanup(&f, "stuck@example.com");
    f.seed_event(organized_meeting(
        &f.calendar_id,
        "other@example.com",
        "Other",
    ));

    f.faults.on_next("CalendarEvent/set", Fault::DropRequest);
    f.upload_and_refresh();
    let cached = f.backend.cached_components();
    assert!(
        cached.values().any(|ical| ical.contains("SUMMARY:Other")),
        "{cached:#?}"
    );

    f.upload_and_refresh();
    assert_eq!(f.server_events().len(), 1, "the next refresh removes it");
    assert_eq!(f.backend.cached_components().len(), 1);
}

#[test]
fn a_failed_decline_removes_nothing_from_the_next_server_of_the_account() {
    let f = Fixture::start();
    decline_with_a_failed_cleanup(&f, "old-server@example.com");

    // The ids are equal for each server.
    let new = Fixture::start();
    let mut meeting = organized_meeting(&new.calendar_id, "new-server@example.com", "Kept");
    meeting.organizer_calendar_address = Some(VERA.to_owned());
    // The user declined this one too, but kept it in the calendar.
    let participants = meeting.participants.as_mut().unwrap();
    participants.get_mut("olga").unwrap()["participationStatus"] = json!("declined");
    let kept = new.seed_event(meeting);
    assert_eq!(f.server_events()[0].id.as_ref(), Some(&kept));
    let client = Client::connect(new.server.origin(), Credentials::none()).expect("client");
    let sync = CalSync::new(client, new.server.account_id(), new.calendar_id.clone())
        .with_server_scheduling(true);
    // SAFETY: a live instance of `JmapCalBackend`.
    unsafe { (*f.backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
    f.upload_and_refresh();

    assert_eq!(new.server_events().len(), 1, "an event of the new server");
}

#[test]
fn calendar_color_retries_on_next_refresh_after_transient_faults_and_adopts_lost_response() {
    let server = MockServer::builder().without_event_source().start();
    let calendar_id = server.with_account_mut(server.account_id(), |account| {
        let id = account.seed_calendar("Personal", true);
        account.calendars.get_mut(&id).unwrap().color = Some("#ff8800".to_owned());
        id
    });

    let dir = common::live::TempDir::new("cal-color-fault");
    common::live::init_gio_defaults();
    let port: u16 = server.origin().rsplit_once(':').unwrap().1.parse().unwrap();
    let source = OwnedSource::new("jmap-cal-color-fault");
    unsafe {
        let cal = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(cal.cast::<ESourceSelectable>(), c"#ff8800".as_ptr());
        let auth =
            e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
        e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
        e_source_authentication_set_port(auth.cast(), port);
        let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
        e_source_security_set_secure(sec.cast(), GFALSE);
    }
    let gtype = register_static::<JmapCalBackend>();
    let raw = unsafe {
        g_object_new(
            gtype,
            c"source".as_ptr(),
            source.as_ptr(),
            c"kind".as_ptr(),
            I_CAL_VEVENT_COMPONENT,
            ptr::null::<std::ffi::c_void>(),
        )
    }
    .cast::<ECalMetaBackend>();
    let db_path = CString::new(dir.path().join("cache.db").to_str().unwrap()).unwrap();
    let mut err: *mut GError = ptr::null_mut();
    let cache = unsafe { e_cal_cache_new(db_path.as_ptr(), ptr::null_mut(), &mut err) };
    assert!(err.is_null());

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let sync = CalSync::new(client, server.account_id(), calendar_id.clone());
    unsafe {
        e_cal_meta_backend_set_cache(raw, cache);
        (*raw.cast::<JmapCalBackend>()).store_connection(sync);
        e_cal_backend_set_writable(raw.cast::<ECalBackend>(), GTRUE);
        e_cal_meta_backend_set_ever_connected(raw, GTRUE);
        e_cal_meta_backend_set_connected_writable(raw, GTRUE);
        e_backend_set_online(raw.cast::<EBackend>(), GTRUE);
    }
    let source_changed = unsafe {
        (&*g_type_class_peek(gtype).cast::<JmapCalBackendClass>())
            .parent_class
            .source_changed
            .unwrap()
    };

    let refresh = || {
        let mut err: *mut GError = ptr::null_mut();
        let ok = unsafe { e_cal_meta_backend_refresh_sync(raw, ptr::null_mut(), &mut err) };
        assert!(err.is_null());
        assert_eq!(ok, GTRUE);
    };
    refresh();

    // F1 on Calendar/set: next normal refresh retries and pushes #33d17a.
    faults.on_next("Calendar/set", Fault::DropRequest);
    unsafe {
        let cal = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(cal.cast::<ESourceSelectable>(), c"#33d17a".as_ptr());
        source_changed(raw);
    }
    refresh();
    let server_color = server.with_account(server.account_id(), |account| {
        account.calendars.get(&calendar_id).unwrap().color.clone()
    });
    assert_eq!(server_color.as_deref(), Some("#33d17a"));

    // F6 (503) on Calendar/set: next normal refresh retries and pushes #3584e4.
    faults.on_next(
        "Calendar/set",
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    );
    unsafe {
        let cal = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(cal.cast::<ESourceSelectable>(), c"#3584e4".as_ptr());
        source_changed(raw);
    }
    refresh();
    let server_color = server.with_account(server.account_id(), |account| {
        account.calendars.get(&calendar_id).unwrap().color.clone()
    });
    assert_eq!(server_color.as_deref(), Some("#3584e4"));

    // F2 (DropResponse) on Calendar/set: server updated to #e01b24; next refresh
    // reads server_color() and adopts without sending a second Calendar/set.
    let sets_before = faults.calls_seen("Calendar/set");
    faults.on_next("Calendar/set", Fault::DropResponse);
    unsafe {
        let cal = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(cal.cast::<ESourceSelectable>(), c"#e01b24".as_ptr());
        source_changed(raw);
    }
    assert_eq!(faults.calls_seen("Calendar/set"), sets_before + 1);
    refresh();
    assert_eq!(
        faults.calls_seen("Calendar/set"),
        sets_before + 1,
        "after lost response, refresh must adopt the server colour without another Calendar/set"
    );

    // F3 (DuplicateRequest) on Calendar/set is idempotent.
    faults.on_next("Calendar/set", Fault::DuplicateRequest);
    unsafe {
        let cal = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(cal.cast::<ESourceSelectable>(), c"#9141ac".as_ptr());
        source_changed(raw);
    }
    let server_color = server.with_account(server.account_id(), |account| {
        account.calendars.get(&calendar_id).unwrap().color.clone()
    });
    assert_eq!(server_color.as_deref(), Some("#9141ac"));

    unsafe {
        g_object_unref(cache.cast());
        g_object_unref(raw.cast());
    }
}

#[test]
fn calendar_color_permanent_refusal_does_not_retry_on_later_refreshes() {
    let server = MockServer::builder().without_event_source().start();
    let calendar_id = server.with_account_mut(server.account_id(), |account| {
        let id = account.seed_calendar("Personal", true);
        account.calendars.get_mut(&id).unwrap().color = Some("#ff8800".to_owned());
        id
    });

    let dir = common::live::TempDir::new("cal-color-refused");
    common::live::init_gio_defaults();
    let port: u16 = server.origin().rsplit_once(':').unwrap().1.parse().unwrap();
    let source = OwnedSource::new("jmap-cal-color-refused");
    unsafe {
        let cal = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(cal.cast::<ESourceSelectable>(), c"#ff8800".as_ptr());
        let auth =
            e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
        e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
        e_source_authentication_set_port(auth.cast(), port);
        let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
        e_source_security_set_secure(sec.cast(), GFALSE);
    }
    let gtype = register_static::<JmapCalBackend>();
    let raw = unsafe {
        g_object_new(
            gtype,
            c"source".as_ptr(),
            source.as_ptr(),
            c"kind".as_ptr(),
            I_CAL_VEVENT_COMPONENT,
            ptr::null::<std::ffi::c_void>(),
        )
    }
    .cast::<ECalMetaBackend>();
    let db_path = CString::new(dir.path().join("cache.db").to_str().unwrap()).unwrap();
    let mut err: *mut GError = ptr::null_mut();
    let cache = unsafe { e_cal_cache_new(db_path.as_ptr(), ptr::null_mut(), &mut err) };
    assert!(err.is_null());

    struct ForbiddenCalendarSet {
        inner: jmap_client::transport::UreqTransport,
        sets_seen: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl jmap_client::transport::Transport for ForbiddenCalendarSet {
        fn execute(
            &self,
            request: jmap_client::transport::HttpRequest<'_>,
        ) -> Result<jmap_client::transport::HttpResponse, jmap_client::transport::TransportError>
        {
            if let Some(body) = request.body
                && let Ok(val) = serde_json::from_slice::<Value>(body)
                && val["methodCalls"][0][0] == "Calendar/set"
            {
                self.sets_seen
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let account_id = val["methodCalls"][0][1]["accountId"].clone();
                let call_id = val["methodCalls"][0][2].clone();
                let id = val["methodCalls"][0][1]["update"]
                    .as_object()
                    .and_then(|m| m.keys().next().cloned())
                    .unwrap_or_default();
                let answer = json!({
                    "methodResponses": [["Calendar/set", {
                        "accountId": account_id,
                        "newState": "1",
                        "notUpdated": { id: { "type": "forbidden", "description": "read-only" } },
                    }, call_id]],
                    "sessionState": "1",
                });
                return Ok(jmap_client::transport::HttpResponse {
                    status: 200,
                    content_type: Some("application/json".to_owned()),
                    body: serde_json::to_vec(&answer).unwrap(),
                    final_url: request.url.to_owned(),
                });
            }
            self.inner.execute(request)
        }
    }

    let sets_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let client = Client::builder()
        .transport(ForbiddenCalendarSet {
            inner: jmap_client::transport::UreqTransport::default(),
            sets_seen: Arc::clone(&sets_seen),
        })
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let sync = CalSync::new(client, server.account_id(), calendar_id.clone());
    unsafe {
        e_cal_meta_backend_set_cache(raw, cache);
        (*raw.cast::<JmapCalBackend>()).store_connection(sync);
        e_cal_backend_set_writable(raw.cast::<ECalBackend>(), GTRUE);
        e_cal_meta_backend_set_ever_connected(raw, GTRUE);
        e_cal_meta_backend_set_connected_writable(raw, GTRUE);
        e_backend_set_online(raw.cast::<EBackend>(), GTRUE);
    }
    let source_changed = unsafe {
        (&*g_type_class_peek(gtype).cast::<JmapCalBackendClass>())
            .parent_class
            .source_changed
            .unwrap()
    };

    let mut err: *mut GError = ptr::null_mut();
    unsafe { e_cal_meta_backend_refresh_sync(raw, ptr::null_mut(), &mut err) };
    assert!(err.is_null());

    unsafe {
        let cal = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(cal.cast::<ESourceSelectable>(), c"#33d17a".as_ptr());
        source_changed(raw);
    }
    let sets_after_refusal = sets_seen.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(sets_after_refusal, 1);

    // Later refresh must not retry a permanently refused colour push.
    let mut err: *mut GError = ptr::null_mut();
    let ok = unsafe { e_cal_meta_backend_refresh_sync(raw, ptr::null_mut(), &mut err) };
    assert!(err.is_null());
    assert_eq!(ok, GTRUE);
    assert_eq!(
        sets_seen.load(std::sync::atomic::Ordering::SeqCst),
        sets_after_refusal,
        "a permanently refused Calendar/set must not be retried on every refresh"
    );

    unsafe {
        g_object_unref(cache.cast());
        g_object_unref(raw.cast());
    }
}
