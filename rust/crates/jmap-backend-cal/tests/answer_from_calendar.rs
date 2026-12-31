// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user answers an invitation to a series, in the calendar or from the mail.
//!
//! Evolution writes the answer only into the series, and gives the changed days with the old
//! status of the user.
//!
//! Runs on a real `ECalMetaBackend` with a SQLite `ECalCache` and the mock JMAP server.

use std::ffi::CString;
use std::ptr;

use eds_sys::{E_CAL_OPERATION_FLAG_NONE, ECalBackendSync};
use gobject_sys::g_type_class_peek;
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::{Value, json};

mod common;
use common::live::{LiveCalBackend, assert_no_gerror};

/// The uid of the series. The cache holds it under the JMAP id `CE1`.
const TEAM: &str = "team@example.com";
const RENAMED: &str = "2026-11-09T09:00:00";
const MOVED: &str = "2026-11-16T09:00:00";
const DECLINED: &str = "2026-11-23T09:00:00";
const DELETED: &str = "2026-11-30T09:00:00";

/// A weekly meeting of Vera. Alice, the user, gave `status`, and declined one day.
fn invitation(status: &str) -> (MockServer, LiveCalBackend) {
    invitation_with(status, json!({ "start": "2026-11-16T14:00:00" }))
}

/// As [`invitation`], with the changes `moved` of the moved day.
fn invitation_with(status: &str, moved: Value) -> (MockServer, LiveCalBackend) {
    let server = MockServer::builder()
        .itip_writer(jmap_ical::scheduling_ical)
        .start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        let calendar = account.seed_calendar("Work", true);
        account.seed_participant_identity("Alice", "mailto:alice@example.com", true);
        let mut event =
            CalendarEvent::simple(calendar.clone(), "Meeting", "2026-11-02T09:00:00", "PT1H")
                .with_recurrence_rule(RecurrenceRule::new("weekly"));
        event.uid = Some(TEAM.to_owned());
        event.is_origin = Some(false);
        event.time_zone = Some("Europe/Berlin".to_owned());
        event.organizer_calendar_address = Some("mailto:vera@example.com".to_owned());
        let participants = json!({
            "v": {
                "@type": "Participant",
                "calendarAddress": "mailto:vera@example.com",
                "participationStatus": "accepted",
                "roles": { "owner": true, "attendee": true },
            },
            "a": {
                "@type": "Participant",
                "calendarAddress": "mailto:alice@example.com",
                "participationStatus": status,
                "roles": { "attendee": true },
            },
        });
        event.participants = serde_json::from_value(participants).unwrap();
        let days = json!({
            RENAMED: { "title": "Review" },
            MOVED: moved,
            DECLINED: { "participants/a/participationStatus": "declined" },
            DELETED: { "excluded": true },
        });
        event.recurrence_overrides = serde_json::from_value(days).unwrap();
        account.seed_calendar_event(event);
        calendar
    });
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();
    enable_server_scheduling(&backend, &server, &calendar);
    // In a declined series, the declined day is not a changed one.
    let count = if status == "declined" { 3 } else { 4 };
    assert_eq!(backend.cached_components().len(), count);
    (server, backend)
}

fn enable_server_scheduling(backend: &LiveCalBackend, server: &MockServer, calendar: &Id) {
    let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
    let sync =
        CalSync::new(client, server.account_id(), calendar.clone()).with_server_scheduling(true);
    // SAFETY: `backend.raw` is a live `JmapCalBackend`.
    unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
}

/// `text` with `status` for Alice.
fn answered(text: &str, status: &str) -> String {
    let text = text.replace("\r\n ", "");
    let lines = text.lines().map(|line| {
        if !line.contains("mailto:alice@") {
            return format!("{line}\r\n");
        }
        let (start, rest) = line.split_once("PARTSTAT=").unwrap();
        let end = rest.find([';', ':']).unwrap();
        format!("{start}PARTSTAT={status}{}\r\n", &rest[end..])
    });
    lines.collect()
}

fn receive(backend: &LiveCalBackend, method: &str, events: &str) {
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nMETHOD:{method}\r\n{events}\
         END:VCALENDAR\r\n"
    );
    let text = CString::new(text).unwrap();
    let mut error = ptr::null_mut();
    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: a static type keeps its class, and the live instance referenced it. The backend
    // is live, the text is valid and `error` is writable.
    unsafe {
        let class = &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>();
        class
            .parent_class
            .parent_class
            .receive_objects_sync
            .unwrap()(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            text.as_ptr(),
            E_CAL_OPERATION_FLAG_NONE,
            &mut error,
        );
    }
    assert_no_gerror(error, "receive_objects_sync");
}

/// The number of answers that the organizer got.
fn replies(server: &MockServer) -> usize {
    server.with_account(server.account_id(), |account| {
        let sent = account.scheduling_outbox.iter();
        sent.filter(|message| message.method == "REPLY").count()
    })
}

/// The rows of the series: first the series, then its changed days.
fn rows(backend: &LiveCalBackend) -> Vec<String> {
    let mut rows: Vec<_> = backend.cached_components().into_values().collect();
    rows.sort_by_key(|row| !row.contains("RRULE"));
    rows
}

#[track_caller]
fn assert_answered(server: &MockServer, status: &str) {
    let event = server.with_account(server.account_id(), |account| {
        let mut events = account.calendar_events.iter();
        let (_, event) = events.next().expect("the series is on the server");
        serde_json::to_value(event).unwrap()
    });
    let people = event["participants"].as_object().unwrap();
    let alice = people
        .values()
        .find(|person| person["calendarAddress"] == "mailto:alice@example.com");
    assert_eq!(alice.unwrap()["participationStatus"], status);
    assert_eq!(
        event["recurrenceOverrides"],
        json!({
            RENAMED: { "title": "Review" },
            MOVED: { "start": "2026-11-16T14:00:00" },
            DECLINED: event["recurrenceOverrides"][DECLINED],
            DELETED: { "excluded": true },
        })
    );
    let declined = event["recurrenceOverrides"][DECLINED].to_string();
    assert!(declined.contains("declined"), "{declined}");
    let sent = server.with_account(server.account_id(), |account| {
        let sent = account.scheduling_outbox.iter();
        sent.map(|message| (message.method.clone(), message.recipient.clone()))
            .collect::<Vec<_>>()
    });
    let reply = ("REPLY".to_owned(), "mailto:vera@example.com".to_owned());
    assert_eq!(sent, [reply], "the organizer gets one answer");
}

/// "Send RSVP" in the calendar gives the rows from the cache, with the answer in the series.
#[test]
fn an_answer_from_the_calendar_counts_for_the_changed_days() {
    for (before, answer) in [
        ("needs-action", "ACCEPTED"),
        ("needs-action", "TENTATIVE"),
        ("tentative", "ACCEPTED"),
    ] {
        let (server, backend) = invitation(before);
        let mut rows = rows(&backend);
        rows[0] = answered(&rows[0], answer);
        receive(&backend, "REPLY", &rows.concat());
        assert_answered(&server, &answer.to_lowercase());
        // The calendar shows the answer on each day, and not only after the next refresh.
        let shown = backend.cached_components().into_values();
        let shown = shown.map(|row| row.replace("\r\n ", ""));
        let has_answer = |row: &String| {
            let mut lines = row.lines();
            let line = lines.find(|line| line.contains("mailto:alice@")).unwrap();
            line.contains(&format!("PARTSTAT={answer}"))
        };
        assert_eq!(shown.filter(has_answer).count(), 3, "{before} {answer}");
    }
}

/// The mail of the organizer has the uid of the series, and no status for any day.
#[test]
fn an_answer_from_the_mail_counts_for_the_changed_days() {
    let (server, backend) = invitation("needs-action");
    let mut rows = mail_of(rows(&backend));
    rows[0] = answered(&rows[0], "ACCEPTED");
    receive(&backend, "REQUEST", &rows.concat());
    assert_answered(&server, "accepted");
}

/// The mail of the organizer for the events in `rows`.
fn mail_of(rows: Vec<String>) -> Vec<String> {
    let mail = rows.into_iter().map(|row| {
        let mail = answered(&row, "NEEDS-ACTION").replace("UID:CE1\r\n", "");
        let lines = mail.lines().filter(|line| !line.starts_with("X-JMAP-"));
        let mail: String = lines.map(|line| format!("{line}\r\n")).collect();
        mail.replace(
            "BEGIN:VEVENT\r\n",
            &format!("BEGIN:VEVENT\r\nUID:{TEAM}\r\n"),
        )
    });
    mail.collect()
}

/// A moved day with a guest list of its own, in which the user has no answer. An override can
/// give the guests other ids than the series.
fn open_day() -> Value {
    json!({
        "start": "2026-11-16T14:00:00",
        "participants": {
            "p1": {
                "@type": "Participant",
                "calendarAddress": "mailto:vera@example.com",
                "participationStatus": "accepted",
                "roles": { "owner": true, "attendee": true },
            },
            "p2": {
                "@type": "Participant",
                "calendarAddress": "mailto:alice@example.com",
                "participationStatus": "needs-action",
                "roles": { "attendee": true },
            },
        },
    })
}

/// The day states "no answer yet" itself. The answer to the series counts for it too.
#[test]
fn an_answer_counts_for_a_day_that_states_no_answer() {
    let (server, backend) = invitation_with("needs-action", open_day());
    let mut rows = rows(&backend);
    rows[0] = answered(&rows[0], "ACCEPTED");
    receive(&backend, "REPLY", &rows.concat());
    let event = server.with_account(server.account_id(), |account| {
        serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
    });
    assert_eq!(
        event["participants"]["a"]["participationStatus"],
        "accepted"
    );
    let day = event["recurrenceOverrides"][MOVED].to_string();
    assert!(!day.contains("needs-action"), "{day}");
    assert!(day.contains("2026-11-16T14:00:00"), "{day}");
    assert!(!day.contains("participants/"), "{day}");
    // One update; the server sends an answer of its own for a day with other guests.
    assert_eq!(replies(&server), 2);
}

/// The backend gives a declined series without its changed days to the server, because EDS
/// deletes them with the series. The answer counts for each day that the user did not answer.
#[test]
fn a_declined_series_counts_for_a_day_that_states_no_answer() {
    let with_status = |status: &str| {
        json!({
            "start": "2026-11-16T14:00:00",
            "participants/a/participationStatus": status,
        })
    };
    for method in ["REPLY", "REQUEST"] {
        for (before, day, expected, count) in [
            ("needs-action", open_day(), "declined", 2),
            ("needs-action", with_status("needs-action"), "declined", 2),
            ("tentative", with_status("tentative"), "declined", 2),
            ("tentative", with_status("needs-action"), "declined", 2),
            // The organizer asks again for one day of a series that the user declined.
            ("declined", open_day(), "declined", 1),
            ("declined", with_status("needs-action"), "declined", 1),
            ("declined", with_status("declined"), "declined", 0),
            // The user has an answer of its own for this day.
            ("declined", with_status("accepted"), "accepted", 0),
            ("needs-action", with_status("accepted"), "accepted", 1),
            ("accepted", with_status("tentative"), "tentative", 1),
        ] {
            let (server, backend) = invitation_with(before, day);
            let series = answered(&rows(&backend)[0], "DECLINED");
            let text = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\n{series}END:VCALENDAR\r\n"
            );
            // SAFETY: a live instance of `JmapCalBackend`.
            let result =
                unsafe { (*backend.raw.cast::<JmapCalBackend>()).answer_declined(&text, true) };
            assert!(result.is_ok(), "{method} {result:?}");
            let event = server.with_account(server.account_id(), |account| {
                serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
            });
            let case = format!("{method} {before} {expected}");
            let series = &event["participants"]["a"]["participationStatus"];
            assert_eq!(series, "declined", "{case}");
            let days = &event["recurrenceOverrides"];
            let moved = &days[MOVED];
            let own = match moved.get("participants") {
                Some(guests) => &guests["p2"]["participationStatus"],
                None => &moved["participants/a/participationStatus"],
            };
            assert_eq!(own, expected, "{case}: {moved}");
            assert_eq!(moved["start"], "2026-11-16T14:00:00", "{case}");
            assert_eq!(days[RENAMED], json!({ "title": "Review" }), "{case}");
            assert_eq!(replies(&server), count, "{case}");
        }
    }
}

/// The mail arrives before the calendar shows the event that the server has already.
#[test]
fn a_declined_series_that_the_calendar_does_not_show_counts_for_an_open_day() {
    let (server, backend) = invitation_with("needs-action", open_day());
    let series = answered(&mail_of(rows(&backend))[0], "DECLINED");
    let text =
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n{series}END:VCALENDAR\r\n");
    // SAFETY: a live instance of `JmapCalBackend`.
    let result = unsafe { (*backend.raw.cast::<JmapCalBackend>()).answer_declined(&text, false) };
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(replies(&server), 2);
    let events = server.with_account(server.account_id(), |account| account.calendar_events.len());
    assert_eq!(events, 0);
}

/// The user answers one day only. The series and its other days keep their status, also a day
/// that the user did not answer yet.
#[test]
fn an_answer_to_one_day_counts_for_no_other_day() {
    let moved = open_day();
    let (server, backend) = invitation_with("accepted", moved.clone());
    let rows = rows(&backend);
    let day = rows.iter().find(|row| row.contains("SUMMARY:Review"));
    receive(&backend, "REPLY", &answered(day.unwrap(), "TENTATIVE"));
    let event = server.with_account(server.account_id(), |account| {
        serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
    });
    let days = &event["recurrenceOverrides"];
    assert!(days[RENAMED].to_string().contains("tentative"), "{days}");
    assert_eq!(days[MOVED], moved);
    let series = &event["participants"]["a"]["participationStatus"];
    assert_eq!(series, "accepted");
}

/// The user declined a day before. The calendar shows it, and the user accepts it now.
#[test]
fn a_new_answer_to_one_day_replaces_the_answer_before() {
    for method in ["REPLY", "REQUEST"] {
        let (server, backend) = invitation("accepted");
        let rows = rows(&backend);
        let day = rows.iter().find(|row| row.contains("PARTSTAT=DECLINED"));
        receive(&backend, method, &answered(day.unwrap(), "ACCEPTED"));
        let event = server.with_account(server.account_id(), |account| {
            serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
        });
        let days = &event["recurrenceOverrides"];
        let day = days[DECLINED].to_string();
        assert!(!day.contains("declined"), "{method} {day}");
        assert_eq!(days[RENAMED], json!({ "title": "Review" }));
        assert_eq!(replies(&server), 1, "{method}");
    }
}

/// Another client writes `status` for the series, and `renamed` for the renamed day.
fn answer_elsewhere(server: &MockServer, status: &str, renamed: &Value) {
    server.with_account_mut(server.account_id(), |account| {
        let (id, event) = account.calendar_events.iter().next().unwrap();
        let (id, mut event) = (id.clone(), serde_json::to_value(event).unwrap());
        event["participants"]["a"]["participationStatus"] = json!(status);
        event["recurrenceOverrides"][RENAMED] = renamed.clone();
        let event = serde_json::from_value(event).unwrap();
        account.calendar_events.transaction(|events| {
            assert!(events.update(&id, event));
        });
    });
}

/// The calendar shows an older answer to the series than the server has. The user answers one
/// day only. That answer stays, and no other day gets an answer.
#[test]
fn an_answer_to_one_day_stays_if_the_answer_to_the_series_is_old() {
    let moved = json!({
        "start": "2026-11-16T14:00:00",
        "participants/a/participationStatus": "needs-action",
    });
    for method in ["REPLY", "REQUEST"] {
        let (server, backend) = invitation_with("tentative", moved.clone());
        let rows = rows(&backend);
        answer_elsewhere(&server, "accepted", &json!({ "title": "Review" }));
        let day = rows.iter().find(|row| row.contains("SUMMARY:Review"));
        receive(&backend, method, &answered(day.unwrap(), "DECLINED"));
        let event = server.with_account(server.account_id(), |account| {
            serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
        });
        let days = &event["recurrenceOverrides"];
        let day = days[RENAMED].to_string();
        assert!(day.contains("declined"), "{method} {day}");
        assert_eq!(days[MOVED], moved, "{method}");
        let series = &event["participants"]["a"]["participationStatus"];
        assert_eq!(series, "accepted", "{method}");
    }
}

/// The calendar does not show yet that the user declined a day in another client.
#[test]
fn an_answer_to_the_series_keeps_an_unseen_answer_to_one_day() {
    let declined = json!({
        "title": "Review",
        "participants/a/participationStatus": "declined",
    });
    for method in ["REPLY", "REQUEST"] {
        for (before, theirs, answer) in [
            ("needs-action", "needs-action", "ACCEPTED"),
            ("needs-action", "accepted", "TENTATIVE"),
            ("tentative", "needs-action", "ACCEPTED"),
            ("tentative", "accepted", "ACCEPTED"),
            ("needs-action", "accepted", "ACCEPTED"),
        ] {
            let (server, backend) = invitation(before);
            let mut rows = rows(&backend);
            if method == "REQUEST" {
                rows = mail_of(rows);
            }
            answer_elsewhere(&server, theirs, &declined);
            rows[0] = answered(&rows[0], answer);
            receive(&backend, method, &rows.concat());
            let event = server.with_account(server.account_id(), |account| {
                serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
            });
            let case = format!("{method} {before} {theirs}");
            let days = &event["recurrenceOverrides"];
            assert_eq!(days[RENAMED], declined, "{case}");
            assert_eq!(days[MOVED], json!({ "start": "2026-11-16T14:00:00" }));
            let series = &event["participants"]["a"]["participationStatus"];
            assert_eq!(series, &answer.to_lowercase(), "{case}");
            let is_new = theirs != answer.to_lowercase();
            assert_eq!(replies(&server), usize::from(is_new), "{case}");
        }
    }
}

/// The organizer invited Alice to one day of the series only. The server holds that day alone.
fn invitation_to_one_day() -> (MockServer, LiveCalBackend) {
    let (server, backend) = invitation("needs-action");
    server.with_account_mut(server.account_id(), |account| {
        let (id, event) = account.calendar_events.iter().next().unwrap();
        let (id, mut event) = (id.clone(), serde_json::to_value(event).unwrap());
        let event = event.as_object_mut().unwrap();
        event.remove("recurrenceRule");
        event.remove("recurrenceOverrides");
        event.insert("start".to_owned(), json!(MOVED));
        event.insert("recurrenceId".to_owned(), json!(MOVED));
        event.insert("recurrenceIdTimeZone".to_owned(), json!("Europe/Berlin"));
        let event = serde_json::from_value(Value::Object(event.clone())).unwrap();
        account.calendar_events.transaction(|events| {
            assert!(events.update(&id, event));
        });
    });
    (server, backend)
}

/// A calendar that does not show the event of the server yet.
fn empty_calendar(server: &MockServer) -> LiveCalBackend {
    let calendar = server.with_account(server.account_id(), |account| {
        let event = account.calendar_events.iter().next().unwrap().1;
        let calendars = event.calendar_ids.as_ref().unwrap();
        calendars.keys().next().unwrap().clone()
    });
    let backend = LiveCalBackend::new(server, &calendar);
    enable_server_scheduling(&backend, server, &calendar);
    assert!(backend.cached_components().is_empty());
    backend
}

/// The mail about the day `id` of the series, which is now at `start`.
fn mail_about(id: &str, start: &str, status: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{TEAM}\r\nRECURRENCE-ID{id}\r\n\
         DTSTART;TZID=Europe/Berlin:{start}\r\nDURATION:PT1H\r\nSUMMARY:Meeting\r\n\
         ORGANIZER:mailto:vera@example.com\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:mailto:vera@example.com\r\n\
         ATTENDEE;PARTSTAT={status}:mailto:alice@example.com\r\nEND:VEVENT\r\n"
    )
}

/// The user answers the mail about that day. The answer goes to the event itself, and the day
/// shows one time. A server can refuse an event that has a `recurrenceId` and changed days.
#[test]
fn an_answer_to_a_day_without_its_series_counts_for_that_event() {
    let in_berlin = ";TZID=Europe/Berlin:20261116T090000";
    for (shown, id, start, answer) in [
        ("the day", in_berlin, "20261116T090000", "ACCEPTED"),
        ("the day", in_berlin, "20261116T090000", "DECLINED"),
        (
            "the day",
            ":20261116T080000Z",
            "20261116T140000",
            "ACCEPTED",
        ),
        ("nothing", in_berlin, "20261116T090000", "ACCEPTED"),
    ] {
        let (server, mut backend) = invitation_to_one_day();
        if shown == "the day" {
            backend.refresh();
        } else {
            backend = empty_calendar(&server);
        }
        receive(&backend, "REQUEST", &mail_about(id, start, answer));
        backend.refresh();
        let case = format!("{shown} {id} {answer}");
        let event = server.with_account(server.account_id(), |account| {
            assert_eq!(account.calendar_events.iter().count(), 1, "{case}");
            serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
        });
        let status = &event["participants"]["a"]["participationStatus"];
        assert_eq!(status, &json!(answer.to_lowercase()), "{case}");
        assert_eq!(event["recurrenceOverrides"], Value::Null, "{case}");
        assert_eq!(event["recurrenceId"], MOVED, "{case}");
        let hour = if start.contains("T14") { "T14" } else { "T09" };
        assert!(event["start"].to_string().contains(hour), "{case} {event}");
        assert_eq!(replies(&server), 1, "{case}");
        assert_eq!(backend.cached_components().len(), 1, "{case}");
    }
}

/// The organizer cancels that day. The event leaves the calendar.
#[test]
fn a_cancellation_of_a_day_without_its_series_deletes_that_event() {
    let (server, backend) = invitation_to_one_day();
    backend.refresh();
    let day = mail_about(
        ";TZID=Europe/Berlin:20261116T090000",
        "20261116T090000",
        "NEEDS-ACTION",
    );
    receive(&backend, "CANCEL", &day);
    let left = server.with_account(server.account_id(), |account| {
        account.calendar_events.iter().count()
    });
    assert_eq!(left, 0);
    assert!(backend.cached_components().is_empty());
}

/// The organizer cancels a different day or hour, which the server does not hold. The event stays
/// as it is, because a server can refuse a changed day beside a `recurrenceId`.
#[test]
fn a_cancellation_of_another_day_keeps_a_day_without_its_series() {
    for (id, start) in [
        (";TZID=Europe/Berlin:20261123T090000", "20261123T090000"),
        // In UTC, these digits are the hour of the invitation.
        (":20261116T080000", "20261116T080000"),
    ] {
        for shown in [true, false] {
            let (server, mut backend) = invitation_to_one_day();
            if shown {
                backend.refresh();
            } else {
                backend = empty_calendar(&server);
            }
            let event = || {
                server.with_account(server.account_id(), |account| {
                    let event = account.calendar_events.iter().next().unwrap().1;
                    serde_json::to_value(event).unwrap()
                })
            };
            let (before, rows) = (event(), backend.cached_components());
            receive(&backend, "CANCEL", &mail_about(id, start, "NEEDS-ACTION"));
            assert_eq!(event(), before, "{id} {shown}");
            assert_eq!(backend.cached_components(), rows, "{id} {shown}");
            assert_eq!(replies(&server), 0, "{id} {shown}");
        }
    }
}

/// The organizer cancels several days in one mail. The event of the one day goes.
#[test]
fn a_cancellation_of_several_days_deletes_a_day_without_its_series() {
    let held = mail_about(
        ";TZID=Europe/Berlin:20261116T090000",
        "20261116T090000",
        "NEEDS-ACTION",
    );
    let other = mail_about(
        ";TZID=Europe/Berlin:20261123T090000",
        "20261123T090000",
        "NEEDS-ACTION",
    );
    for days in [format!("{held}{other}"), format!("{other}{held}")] {
        let (server, backend) = invitation_to_one_day();
        backend.refresh();
        let sets = || {
            let calls = server.method_calls();
            calls
                .iter()
                .filter(|call| *call == "CalendarEvent/set")
                .count()
        };
        let before = sets();
        receive(&backend, "CANCEL", &days);
        assert_eq!(sets() - before, 1, "only the deletion: {days}");
        let left = server.with_account(server.account_id(), |account| {
            account.calendar_events.iter().count()
        });
        assert_eq!(left, 0, "{days}");
        assert!(backend.cached_components().is_empty(), "{days}");
    }
}

/// Exchange writes the Windows name of a time zone, and the server stores the usual name.
#[test]
fn an_answer_to_a_day_with_a_windows_time_zone_counts_for_that_event() {
    let (server, backend) = invitation_to_one_day();
    backend.refresh();
    let id = ";TZID=Europe/Berlin:20261116T090000";
    let day = mail_about(id, "20261116T090000", "ACCEPTED");
    let zone = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n\
        BEGIN:STANDARD\r\nDTSTART:16010101T030000\r\nTZOFFSETFROM:+0200\r\n\
        TZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\n\
        BEGIN:DAYLIGHT\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:+0100\r\n\
        TZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\nEND:DAYLIGHT\r\n\
        END:VTIMEZONE\r\n";
    let text = format!("{zone}{day}").replace("Europe/Berlin", "W. Europe Standard Time");
    receive(&backend, "REQUEST", &text);
    let event = server.with_account(server.account_id(), |account| {
        serde_json::to_value(account.calendar_events.iter().next().unwrap().1).unwrap()
    });
    assert_eq!(
        event["participants"]["a"]["participationStatus"],
        "accepted"
    );
    assert_eq!(event["recurrenceOverrides"], Value::Null);
    assert_eq!(event["start"], MOVED);
    assert_eq!(event["timeZone"], "Europe/Berlin");
}
