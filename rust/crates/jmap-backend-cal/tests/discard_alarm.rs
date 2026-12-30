// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Functional tests for `ECalBackendSync::discard_alarm_sync` on a real
//! `ECalMetaBackend` with a SQLite `ECalCache` and mock JMAP server.
//!
//! Covers one-off events, detached recurrence occurrences, unexploded
//! recurrence occurrences (master fallback), empty recurrence ids, missing or
//! null uids, missing cache, and null or unknown alarm uids.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::ptr;

use eds_sys::{
    E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND, E_CAL_OPERATION_FLAG_NONE, ECalBackendSync, ECalComponent,
    ECalMetaBackend, e_cal_cache_get_component, e_cal_client_error_quark,
    e_cal_component_get_alarm_uids,
};
use glib_sys::{GError, GFALSE, g_error_free, g_free, g_slist_free_full, gchar};
use gobject_sys::{g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_cal::marshal::stamped;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::{CalSync, ComponentInfo};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::{Value, json};

mod common;
use common::live::LiveCalBackend;

const ALERT_KEY: &str = "r1";
const START: &str = "2026-11-02T09:00:00";
const OVERRIDE_LOCAL: &str = "2026-11-16T09:00:00";
const OVERRIDE_RID: &str = "20261116T090000Z";
const ORGANIZER: &str = "mailto:olga@example.com";
const GUEST: &str = "mailto:gus@example.com";

fn reminder() -> Value {
    json!({
        "@type": "Alert",
        "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
        "action": "display",
    })
}

fn server_with_calendar() -> (MockServer, Id) {
    let server = MockServer::builder()
        .itip_writer(jmap_ical::scheduling_ical)
        .start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_participant_identity("Olga", ORGANIZER, true);
        account.seed_calendar("Personal", true)
    });
    (server, calendar)
}

fn enable_server_scheduling(backend: &LiveCalBackend, server: &MockServer, calendar: &Id) {
    let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
    let sync =
        CalSync::new(client, server.account_id(), calendar.clone()).with_server_scheduling(true);
    // SAFETY: `backend.raw` is a live `JmapCalBackend`.
    unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
}

fn discard_alarm(
    raw: *mut ECalMetaBackend,
    uid: Option<&str>,
    rid: Option<&str>,
    auid: Option<&str>,
) -> *mut GError {
    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: live instance keeps its class referenced.
    let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
    let vfunc = class
        .parent_class
        .parent_class
        .discard_alarm_sync
        .expect("discard_alarm_sync is installed");

    let c_uid = uid.map(|s| CString::new(s).unwrap());
    let c_rid = rid.map(|s| CString::new(s).unwrap());
    let c_auid = auid.map(|s| CString::new(s).unwrap());
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: `raw` is a live `JmapCalBackend`, strings are valid or NULL, error is writable.
    unsafe {
        vfunc(
            raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            c_uid.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            c_rid.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            c_auid.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            E_CAL_OPERATION_FLAG_NONE,
            &mut error,
        );
    }
    error
}

fn first_alarm_uid(backend: &LiveCalBackend, uid: &str, rid: Option<&str>) -> String {
    alarm_uids(backend, uid, rid).swap_remove(0)
}

fn alarm_uids(backend: &LiveCalBackend, uid: &str, rid: Option<&str>) -> Vec<String> {
    let c_uid = CString::new(uid).unwrap();
    let c_rid = rid.map(|s| CString::new(s).unwrap());
    let mut comp: *mut ECalComponent = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: `backend.cache` is a live `ECalCache` and pointers are valid.
    let ok = unsafe {
        e_cal_cache_get_component(
            backend.cache,
            c_uid.as_ptr(),
            c_rid.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            &mut comp,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(error.is_null(), "cache lookup failed");
    assert_ne!(ok, GFALSE, "component not found in cache");
    assert!(!comp.is_null());

    // SAFETY: `comp` is a live `ECalComponent`; returned GSList owns GLib strings.
    unsafe {
        let uids = e_cal_component_get_alarm_uids(comp);
        assert!(!uids.is_null(), "component has no alarms");
        let mut names = Vec::new();
        let mut link = uids;
        while !link.is_null() {
            names.push(read_string((*link).data.cast::<gchar>()).expect("alarm uid"));
            link = (*link).next;
        }
        g_slist_free_full(uids, Some(g_free));
        g_object_unref(comp.cast());
        names
    }
}

fn assert_not_found(error: *mut GError) {
    assert!(
        !error.is_null(),
        "expected OBJECT_NOT_FOUND error, got success"
    );
    // SAFETY: `error` is a non-NULL owned `GError`.
    unsafe {
        assert_eq!((*error).domain, e_cal_client_error_quark());
        assert_eq!((*error).code, E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND as i32);
        g_error_free(error);
    }
}

fn server_event_alerts(server: &MockServer, event_id: &Id) -> BTreeMap<String, Value> {
    let state = server.state();
    let state = state.lock().expect("mock state lock");
    state
        .account(&server.account_id())
        .unwrap()
        .calendar_events
        .get(event_id)
        .expect("event exists on server")
        .alerts
        .clone()
        .unwrap_or_default()
}

#[test]
fn dismissing_a_one_off_reminder_acknowledges_the_alert_and_sends_no_scheduling_mail() {
    // `without_scheduling()` makes the mock reject any `CalendarEvent/set` that carries
    // `sendSchedulingMessages: true`, proving `discard_alarm_sync` suppresses scheduling.
    let server = MockServer::builder()
        .itip_writer(jmap_ical::scheduling_ical)
        .without_scheduling()
        .start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_participant_identity("Olga", ORGANIZER, true);
        account.seed_calendar("Personal", true)
    });
    let uid = "urn:example:discard:meeting";
    let event_id = server.with_account_mut(server.account_id(), |account| {
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(calendar.clone(), "Design review", START, "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(uid.to_owned());
        event.organizer_calendar_address = Some(ORGANIZER.to_owned());
        event.participants = Some(
            [
                (
                    "olga".to_owned(),
                    json!({"@type": "Participant", "calendarAddress": ORGANIZER,
                           "roles": {"owner": true, "attendee": true}}),
                ),
                (
                    "gus".to_owned(),
                    json!({"@type": "Participant", "calendarAddress": GUEST,
                           "roles": {"attendee": true}}),
                ),
            ]
            .into(),
        );
        event.alerts = Some([(ALERT_KEY.to_owned(), reminder())].into());
        account.calendar_events.seed_with_id(id.clone(), event);
        id
    });

    let backend = LiveCalBackend::new(&server, &calendar);
    enable_server_scheduling(&backend, &server, &calendar);
    backend.refresh();

    let auid = first_alarm_uid(&backend, event_id.as_str(), None);
    let error = discard_alarm(backend.raw, Some(event_id.as_str()), None, Some(&auid));
    assert!(error.is_null(), "discard_alarm_sync failed");

    let alerts = server_event_alerts(&server, &event_id);
    assert!(
        alerts
            .get(ALERT_KEY)
            .and_then(|a| a.get("acknowledged"))
            .is_some(),
        "server alert was not acknowledged: {alerts:?}"
    );

    let sent = {
        let state = server.state();
        let state = state.lock().unwrap();
        state
            .account(&server.account_id())
            .unwrap()
            .scheduling_outbox
            .len()
    };
    assert_eq!(sent, 0, "dismissing a reminder must not mail the guests");
}

#[test]
fn dismissing_a_cached_recurrence_occurrence_acknowledges_that_override() {
    let (server, calendar) = server_with_calendar();
    let uid = "urn:example:discard:override";
    let event_id = server.with_account_mut(server.account_id(), |account| {
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(calendar.clone(), "Weekly sync", START, "PT30M")
            .with_recurrence_rule(RecurrenceRule::new("weekly"));
        event.id = Some(id.clone());
        event.uid = Some(uid.to_owned());
        event.alerts = Some([(ALERT_KEY.to_owned(), reminder())].into());
        event.recurrence_overrides = Some(BTreeMap::from([(
            OVERRIDE_LOCAL.to_owned(),
            json!({
                "title": "Weekly sync (special)",
                "alerts": {
                    ALERT_KEY: reminder()
                }
            }),
        )]));
        account.calendar_events.seed_with_id(id.clone(), event);
        id
    });

    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();

    let auid = first_alarm_uid(&backend, event_id.as_str(), Some(OVERRIDE_RID));
    let error = discard_alarm(
        backend.raw,
        Some(event_id.as_str()),
        Some(OVERRIDE_RID),
        Some(&auid),
    );
    assert!(error.is_null(), "discard_alarm_sync on override failed");

    let state = server.state();
    let state = state.lock().unwrap();
    let event = state
        .account(&server.account_id())
        .unwrap()
        .calendar_events
        .get(&event_id)
        .expect("event exists");
    let override_ack = event
        .recurrence_overrides
        .as_ref()
        .and_then(|ov| ov.get(OVERRIDE_LOCAL))
        .and_then(|patch| patch.get("alerts"))
        .and_then(|alerts| alerts.get(ALERT_KEY))
        .and_then(|alert| alert.get("acknowledged"));
    assert!(
        override_ack.is_some(),
        "detached occurrence alert was not acknowledged: {:?}",
        event.recurrence_overrides
    );
}

#[test]
fn dismissing_an_unexploded_occurrence_falls_back_to_the_master_event() {
    let (server, calendar) = server_with_calendar();
    let uid = "urn:example:discard:series";
    let event_id = server.with_account_mut(server.account_id(), |account| {
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(calendar.clone(), "Weekly sync", START, "PT30M")
            .with_recurrence_rule(RecurrenceRule::new("weekly"));
        event.id = Some(id.clone());
        event.uid = Some(uid.to_owned());
        event.alerts = Some([(ALERT_KEY.to_owned(), reminder())].into());
        account.calendar_events.seed_with_id(id.clone(), event);
        id
    });

    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();

    // The cache holds only the master event, not the synthetic occurrence rid.
    let auid = first_alarm_uid(&backend, event_id.as_str(), None);
    let error = discard_alarm(
        backend.raw,
        Some(event_id.as_str()),
        Some(OVERRIDE_RID),
        Some(&auid),
    );
    assert!(
        error.is_null(),
        "discard_alarm_sync on unexploded occurrence failed"
    );

    let alerts = server_event_alerts(&server, &event_id);
    assert!(
        alerts
            .get(ALERT_KEY)
            .and_then(|a| a.get("acknowledged"))
            .is_some(),
        "master alert was not acknowledged via fallback: {alerts:?}"
    );
}

#[test]
fn dismissing_with_empty_rid_acknowledges_the_master_event() {
    let (server, calendar) = server_with_calendar();
    let uid = "urn:example:discard:empty-rid";
    let event_id = server.with_account_mut(server.account_id(), |account| {
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(calendar.clone(), "Dentist", START, "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(uid.to_owned());
        event.alerts = Some([(ALERT_KEY.to_owned(), reminder())].into());
        account.calendar_events.seed_with_id(id.clone(), event);
        id
    });

    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();

    let auid = first_alarm_uid(&backend, event_id.as_str(), None);
    let error = discard_alarm(backend.raw, Some(event_id.as_str()), Some(""), Some(&auid));
    assert!(error.is_null(), "discard_alarm_sync with empty rid failed");

    let alerts = server_event_alerts(&server, &event_id);
    assert!(
        alerts
            .get(ALERT_KEY)
            .and_then(|a| a.get("acknowledged"))
            .is_some(),
        "alert was not acknowledged with empty rid: {alerts:?}"
    );
}

#[test]
fn dismissing_missing_or_null_uid_reports_object_not_found() {
    let (server, calendar) = server_with_calendar();
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();

    assert_not_found(discard_alarm(backend.raw, None, None, Some("any")));
    assert_not_found(discard_alarm(
        backend.raw,
        Some("no-such-uid"),
        None,
        Some("any"),
    ));
    assert_not_found(discard_alarm(
        backend.raw,
        Some("no-such-uid"),
        Some(OVERRIDE_RID),
        Some("any"),
    ));
}

#[test]
fn dismissing_null_or_unknown_auid_reports_object_not_found_and_leaves_event_unchanged() {
    let (server, calendar) = server_with_calendar();
    let uid = "urn:example:discard:bad-auid";
    let event_id = server.with_account_mut(server.account_id(), |account| {
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(calendar.clone(), "Dentist", START, "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(uid.to_owned());
        event.alerts = Some([(ALERT_KEY.to_owned(), reminder())].into());
        account.calendar_events.seed_with_id(id.clone(), event);
        id
    });

    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();

    assert_not_found(discard_alarm(
        backend.raw,
        Some(event_id.as_str()),
        None,
        None,
    ));
    assert_not_found(discard_alarm(
        backend.raw,
        Some(event_id.as_str()),
        None,
        Some("no-such-alarm-uid"),
    ));

    let alerts = server_event_alerts(&server, &event_id);
    assert!(
        alerts
            .get(ALERT_KEY)
            .and_then(|a| a.get("acknowledged"))
            .is_none(),
        "invalid auid must not acknowledge the alert: {alerts:?}"
    );
}

/// An event with a reminder for each of `keys`, in a calendar that shows it.
fn event_with_reminders(keys: &[&str]) -> (MockServer, LiveCalBackend, Id) {
    let (server, calendar) = server_with_calendar();
    let id = server.with_account_mut(server.account_id(), |account| {
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(calendar.clone(), "Dentist", START, "PT30M");
        event.id = Some(id.clone());
        event.uid = Some("urn:example:discard:shown".to_owned());
        event.alerts = Some(
            keys.iter()
                .map(|key| ((*key).to_owned(), reminder()))
                .collect(),
        );
        account.calendar_events.seed_with_id(id.clone(), event);
        id
    });
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();
    (server, backend, id)
}

fn acknowledged(server: &MockServer, id: &Id) -> Vec<String> {
    let alerts = server_event_alerts(server, id).into_iter();
    let done = alerts.filter(|(_, alert)| alert.get("acknowledged").is_some());
    done.map(|(key, _)| key).collect()
}

/// The reminder window keeps the names of the reminders that it shows.
#[test]
fn two_shown_reminders_of_one_event_are_both_dismissed() {
    // The text folds these two before the place where they differ.
    let long = ["1", "2"].map(|end| "k".repeat(120) + end);
    let keys = ["r1", "r2", long[0].as_str(), long[1].as_str()];
    let (server, backend, id) = event_with_reminders(&keys);
    let shown = alarm_uids(&backend, id.as_str(), None);
    assert_eq!(shown.len(), keys.len());
    for (count, auid) in (1..).zip(&shown) {
        let error = discard_alarm(backend.raw, Some(id.as_str()), None, Some(auid));
        assert!(error.is_null(), "{auid}");
        assert_eq!(acknowledged(&server, &id).len(), count, "{auid}");
    }
}

#[test]
fn a_shown_reminder_is_dismissed_after_another_client_changed_the_event() {
    let (server, backend, id) = event_with_reminders(&["r1"]);
    let shown = first_alarm_uid(&backend, id.as_str(), None);
    server.with_account_mut(server.account_id(), |account| {
        let mut event = account.calendar_events.get(&id).unwrap().clone();
        event.title = Some("Dentist, floor 2".to_owned());
        let events = &mut account.calendar_events;
        assert!(events.transaction(|events| events.update(&id, event)));
    });
    backend.refresh();
    let error = discard_alarm(backend.raw, Some(id.as_str()), None, Some(&shown));
    assert!(error.is_null());
    assert_eq!(acknowledged(&server, &id), ["r1"]);
}

#[test]
fn only_a_reminder_gets_a_name_for_eds() {
    let text = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:E1\r\nBEGIN:VALARM\r\nUID:r1\r\n \
                -rest\r\nACTION:DISPLAY\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n\
                END:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:E1\r\nEND:VEVENT\r\n\
                END:VCALENDAR\r\n";
    let info = ComponentInfo {
        uid: "E1".to_owned(),
        revision: "v1".to_owned(),
        icalendar: text.to_owned(),
    };
    let stamped = stamped(&info).replace("X-JMAP-BASE:v1\r\n", "");
    let name = "UID:r1\r\n -rest\r\n";
    let named = format!("{name}X-EVOLUTION-ALARM-{name}");
    assert_eq!(stamped, text.replace(name, &named));
}
