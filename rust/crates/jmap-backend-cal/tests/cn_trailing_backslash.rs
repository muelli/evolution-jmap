// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A guest name that ends in a backslash must not damage `ORGANIZER` or
//! `ATTENDEE` lines when passing through libical in either direction.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OPERATION_FLAG_NONE, ECalBackendSync, I_CAL_ATTENDEE_PROPERTY,
    I_CAL_ORGANIZER_PROPERTY, I_CAL_VEVENT_COMPONENT, e_util_free_nullable_object_slist,
    i_cal_component_get_first_component, i_cal_component_get_first_property,
    i_cal_component_get_next_property, i_cal_property_get_parameter_as_string,
    i_cal_property_get_value_as_string,
};
use glib_sys::{GError, GSList, g_error_free, g_free, g_slist_free, g_slist_prepend};
use gobject_sys::{g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_cal::marshal;
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials};
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

mod common;
use common::live::LiveCalBackend;

/// The iCalendar text after libical parses and writes it twice, as EDS does.
fn through_libical(ical: &str) -> String {
    let mut ical = ical.to_owned();
    for _ in 0..2 {
        let component = marshal::component_from_ical(&ical);
        assert!(!component.is_null(), "libical returned NULL");
        // SAFETY: live component, unreffed immediately after serialization.
        unsafe {
            ical = marshal::ical_from_component(component).unwrap();
            marshal::component_unref(component);
        }
    }
    ical
}

/// Runs `modify_objects_sync` on the live backend, as Evolution does on save.
fn modify(backend: &LiveCalBackend, calobj: &str) -> Result<(), String> {
    let gtype = register_static::<JmapCalBackend>();
    let object = CString::new(calobj).unwrap();
    let (mut old, mut new): (*mut GSList, *mut GSList) = (ptr::null_mut(), ptr::null_mut());
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live backend instance with valid class and vfunc arguments.
    unsafe {
        let class = &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>();
        let vfunc = class.parent_class.parent_class.modify_objects_sync.unwrap();
        let list = g_slist_prepend(ptr::null_mut(), object.as_ptr().cast_mut().cast());
        vfunc(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            list,
            E_CAL_OBJ_MOD_ALL,
            E_CAL_OPERATION_FLAG_NONE,
            &mut old,
            &mut new,
            &mut error,
        );
        g_slist_free(list);
        e_util_free_nullable_object_slist(old);
        e_util_free_nullable_object_slist(new);
        if !error.is_null() {
            let message = CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned();
            g_error_free(error);
            return Err(message);
        }
    }
    Ok(())
}

fn setup(extra: Value) -> (MockServer, Client, Id, LiveCalBackend, String) {
    let server = MockServer::builder().start();
    let calendar = server.with_account_mut(server.account_id(), |a| a.seed_calendar("Work", true));
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let event = CalendarEvent::simple(calendar.clone(), "Lunch", "2026-12-10T10:00:00", "PT1H");
    let mut value = serde_json::to_value(event).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let event: CalendarEvent = serde_json::from_value(value).unwrap();
    let id = client
        .event_create(&server.account_id(), &event)
        .unwrap()
        .id
        .unwrap();
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();
    let shown = backend.cached_component_ical(id.as_str());
    (server, client, id, backend, shown)
}

fn on_server(server: &MockServer, client: &Client, id: &Id) -> Value {
    let list = client
        .event_get(&server.account_id(), std::slice::from_ref(id))
        .unwrap()
        .list;
    serde_json::to_value(&list[0]).unwrap()
}

fn event_with_trailing_backslash_guests() -> CalendarEvent {
    serde_json::from_value(json!({
        "@type": "Event",
        "id": "E1",
        "uid": "u-backslash",
        "title": "Lunch",
        "start": "2026-12-10T10:00:00",
        "duration": "PT1H",
        "organizerCalendarAddress": "mailto:alice@example.org",
        "participants": {
            "org": {
                "@type": "Participant",
                "name": "Smith, Alice\\",
                "calendarAddress": "mailto:alice@example.org",
                "sentBy": "sec@example.org",
                "roles": { "owner": true }
            },
            "bob": {
                "@type": "Participant",
                "name": "Doe, Bob\\",
                "calendarAddress": "mailto:bob@example.org",
                "participationStatus": "accepted",
                "expectReply": true,
                "roles": { "attendee": true }
            },
            "carol": {
                "@type": "Participant",
                "name": "Carol\\",
                "calendarAddress": "mailto:carol@example.org",
                "roles": { "optional": true }
            },
            "slash": {
                "@type": "Participant",
                "name": "\\",
                "calendarAddress": "mailto:slash@example.org",
                "roles": { "attendee": true }
            },
            "eve": {
                "@type": "Participant",
                "name": "Eve \\\\",
                "calendarAddress": "mailto:eve@example.org",
                "roles": { "attendee": true }
            },
            "frank": {
                "@type": "Participant",
                "name": "Frank\\Mid",
                "calendarAddress": "mailto:frank@example.org",
                "roles": { "attendee": true }
            }
        }
    }))
    .unwrap()
}

#[test]
fn server_to_evolution_keeps_guest_addresses_and_parameters_through_libical() {
    let event = event_with_trailing_backslash_guests();
    let drawn = event_to_ical(&event);
    let after_libical = through_libical(&drawn);

    // Inspect the component directly through libical's C API.
    let cal = marshal::component_from_ical(&after_libical);
    assert!(!cal.is_null());
    // SAFETY: live libical components and properties; freed before return.
    unsafe {
        let vevent = i_cal_component_get_first_component(cal, I_CAL_VEVENT_COMPONENT);
        assert!(!vevent.is_null());

        let org = i_cal_component_get_first_property(vevent, I_CAL_ORGANIZER_PROPERTY);
        assert!(!org.is_null(), "ORGANIZER lost:\n{after_libical}");
        let org_val = i_cal_property_get_value_as_string(org);
        assert_eq!(
            CStr::from_ptr(org_val).to_string_lossy(),
            "mailto:alice@example.org",
            "ORGANIZER address damaged by libical:\n{after_libical}"
        );
        g_free(org_val.cast());
        let sent_by = i_cal_property_get_parameter_as_string(org, c"SENT-BY".as_ptr());
        assert!(
            !sent_by.is_null(),
            "ORGANIZER SENT-BY lost:\n{after_libical}"
        );
        assert_eq!(
            CStr::from_ptr(sent_by).to_string_lossy(),
            "mailto:sec@example.org"
        );
        g_free(sent_by.cast());
        g_object_unref(org.cast());

        let mut attendees = Vec::new();
        let mut prop = i_cal_component_get_first_property(vevent, I_CAL_ATTENDEE_PROPERTY);
        while !prop.is_null() {
            let val = i_cal_property_get_value_as_string(prop);
            let addr = CStr::from_ptr(val).to_string_lossy().into_owned();
            g_free(val.cast());
            let partstat = i_cal_property_get_parameter_as_string(prop, c"PARTSTAT".as_ptr());
            let partstat = if partstat.is_null() {
                None
            } else {
                let s = CStr::from_ptr(partstat).to_string_lossy().into_owned();
                g_free(partstat.cast());
                Some(s)
            };
            let role = i_cal_property_get_parameter_as_string(prop, c"ROLE".as_ptr());
            let role = if role.is_null() {
                None
            } else {
                let s = CStr::from_ptr(role).to_string_lossy().into_owned();
                g_free(role.cast());
                Some(s)
            };
            attendees.push((addr, role, partstat));
            g_object_unref(prop.cast());
            prop = i_cal_component_get_next_property(vevent, I_CAL_ATTENDEE_PROPERTY);
        }
        g_object_unref(vevent.cast());
        marshal::component_unref(cal);

        assert!(
            attendees
                .iter()
                .any(|(a, r, p)| a == "mailto:bob@example.org"
                    && r.as_deref() == Some("REQ-PARTICIPANT")
                    && p.as_deref() == Some("ACCEPTED")),
            "Bob attendee damaged: {attendees:?}\n{after_libical}"
        );
        assert!(
            attendees
                .iter()
                .any(|(a, r, _)| a == "mailto:carol@example.org"
                    && r.as_deref() == Some("OPT-PARTICIPANT")),
            "Carol attendee damaged: {attendees:?}\n{after_libical}"
        );
        assert!(
            attendees
                .iter()
                .any(|(a, _, _)| a == "mailto:slash@example.org"),
            "Slash attendee damaged: {attendees:?}\n{after_libical}"
        );
        assert!(
            attendees
                .iter()
                .any(|(a, _, _)| a == "mailto:eve@example.org"),
            "Eve attendee damaged: {attendees:?}\n{after_libical}"
        );
        assert!(
            attendees
                .iter()
                .any(|(a, _, _)| a == "mailto:frank@example.org"),
            "Frank attendee damaged: {attendees:?}\n{after_libical}"
        );
    }

    // No diff when saving back without editing any guest.
    let reparsed = ical_to_event(&after_libical).unwrap();
    let patch = jmap_cal_sync::patch::diff(&event, &reparsed);
    assert!(patch.is_empty(), "unedited event produced patch: {patch:?}");
}

#[test]
fn unedited_guest_with_trailing_backslash_stays_unchanged_on_server() {
    let event = event_with_trailing_backslash_guests();
    let extra = json!({
        "organizerCalendarAddress": event.organizer_calendar_address,
        "participants": event.participants,
    });
    let (server, client, id, backend, shown) = setup(extra);

    // Edit only the event title and save back through live EDS.
    let edited = shown.replace("SUMMARY:Lunch", "SUMMARY:Dinner");
    assert_ne!(edited, shown);
    modify(&backend, &edited).expect("title-only save succeeds");

    let saved = on_server(&server, &client, &id);
    assert_eq!(saved["title"], "Dinner");
    assert_eq!(
        saved["organizerCalendarAddress"],
        "mailto:alice@example.org"
    );
    assert_eq!(saved["participants"]["org"]["name"], "Smith, Alice\\");
    assert_eq!(saved["participants"]["bob"]["name"], "Doe, Bob\\");
    assert_eq!(
        saved["participants"]["bob"]["participationStatus"],
        "accepted"
    );
    assert_eq!(saved["participants"]["carol"]["name"], "Carol\\");
    assert_eq!(saved["participants"]["carol"]["roles"]["optional"], true);
    assert_eq!(saved["participants"]["slash"]["name"], "\\");
    assert_eq!(saved["participants"]["eve"]["name"], "Eve \\\\");
    assert_eq!(saved["participants"]["frank"]["name"], "Frank\\Mid");

    // Edit only Bob's status; Bob's name on the server must stay untouched.
    let shown2 = backend.cached_component_ical(id.as_str());
    let declined = shown2.replace("PARTSTAT=ACCEPTED", "PARTSTAT=DECLINED");
    assert_ne!(
        declined, shown2,
        "Bob's PARTSTAT missing from cache:\n{shown2}"
    );
    modify(&backend, &declined).expect("status-only save succeeds");

    let saved2 = on_server(&server, &client, &id);
    assert_eq!(
        saved2["participants"]["bob"]["participationStatus"],
        "declined"
    );
    assert_eq!(saved2["participants"]["bob"]["name"], "Doe, Bob\\");
}

#[test]
fn edit_back_to_server_with_quoted_cn_ending_in_backslash_keeps_guest_and_parameters() {
    let (server, client, id, backend, shown) = setup(json!({}));

    // Simulate Evolution writing a quoted CN with one backslash directly before
    // the closing quote, then `:mailto:` or `;ROLE=...`, and sending it to EDS.
    let edited = shown.replace(
        "END:VEVENT",
        "ORGANIZER;CN=\"Smith, Alice\\\":mailto:alice@example.org\r\n\
         ATTENDEE;CN=\"Doe, Bob\\\";ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:bob@example.org\r\n\
         END:VEVENT",
    );
    assert_ne!(edited, shown);
    modify(&backend, &edited).expect("save with trailing-backslash CN succeeds");

    let saved = on_server(&server, &client, &id);
    assert_eq!(
        saved["organizerCalendarAddress"], "mailto:alice@example.org",
        "organizer lost on save: {saved}"
    );
    let participants = saved["participants"]
        .as_object()
        .expect("participants saved");
    let alice = participants
        .values()
        .find(|p| p["calendarAddress"] == "mailto:alice@example.org")
        .expect("Alice saved");
    assert_eq!(alice["name"], "Smith, Alice\\");
    let bob = participants
        .values()
        .find(|p| p["calendarAddress"] == "mailto:bob@example.org")
        .expect("Bob saved");
    assert_eq!(bob["name"], "Doe, Bob\\");
    assert_eq!(bob["participationStatus"], "accepted");

    // A later title edit through the cached component must keep both guests unchanged.
    backend.refresh();
    let cached = backend.cached_component_ical(id.as_str());
    let retitled = cached.replace("SUMMARY:Lunch", "SUMMARY:Brunch");
    assert_ne!(retitled, cached);
    modify(&backend, &retitled).expect("follow-up title edit succeeds");

    let saved2 = on_server(&server, &client, &id);
    assert_eq!(saved2["title"], "Brunch");
    let participants2 = saved2["participants"].as_object().unwrap();
    let alice2 = participants2
        .values()
        .find(|p| p["calendarAddress"] == "mailto:alice@example.org")
        .expect("Alice kept after follow-up edit");
    assert_eq!(alice2["name"], "Smith, Alice\\");
    let bob2 = participants2
        .values()
        .find(|p| p["calendarAddress"] == "mailto:bob@example.org")
        .expect("Bob kept after follow-up edit");
    assert_eq!(bob2["name"], "Doe, Bob\\");
    assert_eq!(bob2["participationStatus"], "accepted");
}

#[test]
fn libical_damages_raw_quoted_cn_ending_in_backslash_and_import_recovers_it() {
    // Raw RFC 5545 quoted CN with one backslash directly before the closing
    // quote, then `:mailto:` or `;ROLE=...`.
    let raw = "BEGIN:VCALENDAR\r\n\
               VERSION:2.0\r\n\
               PRODID:-//Test//Test//EN\r\n\
               BEGIN:VEVENT\r\n\
               UID:raw-libical-1\r\n\
               DTSTART:20261210T100000Z\r\n\
               DURATION:PT1H\r\n\
               SUMMARY:Lunch\r\n\
               ORGANIZER;CN=\"Smith, Alice\\\":mailto:alice@example.org\r\n\
               ATTENDEE;CN=\"Doe, Bob\\\";ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:bob@example.org\r\n\
               END:VEVENT\r\n\
               END:VCALENDAR\r\n";

    // Passing this raw line through libical damages the lines: libical turns
    // the first `;` into `:` and places the parameters inside the value.
    let damaged = through_libical(raw);
    assert!(
        damaged.contains("ORGANIZER:CN=\"Smith, Alice\\\":mailto:alice@example.org"),
        "expected libical to damage quoted CN with trailing backslash:\n{damaged}"
    );

    // Import recovers both the raw RFC 5545 text and the libical-damaged text.
    for input in [raw, damaged.as_str()] {
        let parsed = ical_to_event(input).expect("import recovers guests");
        assert_eq!(
            parsed.organizer_calendar_address.as_deref(),
            Some("mailto:alice@example.org")
        );
        let participants = parsed.participants.as_ref().expect("participants");
        let alice = participants
            .values()
            .find(|p| p["calendarAddress"] == "mailto:alice@example.org")
            .expect("Alice recovered");
        assert_eq!(alice["name"], "Smith, Alice\\");
        let bob = participants
            .values()
            .find(|p| p["calendarAddress"] == "mailto:bob@example.org")
            .expect("Bob recovered");
        assert_eq!(bob["name"], "Doe, Bob\\");
        assert_eq!(bob["participationStatus"], "accepted");
    }
}
