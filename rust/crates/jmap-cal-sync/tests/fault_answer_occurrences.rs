// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The answer to one occurrence of an invited series, when its write arrives but its response
//! does not. The next try must not write it again: the organizer would get a second reply.

use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use jmap_test_support::{Fault, FaultTransport};
use serde_json::json;

const OLGA: &str = "mailto:olga@example.com";
const VERA: &str = "mailto:vera@example.com";
const START: &str = "2026-11-02T09:00:00";
const OVERRIDE_RID: &str = "20261109T090000Z";

fn seed_invited_series(server: &MockServer, calendar: &jmap_proto::Id, uid: &str) {
    let other = Client::connect(server.origin(), Credentials::none()).unwrap();
    let mut series = CalendarEvent::simple(calendar.clone(), "Weekly Review", START, "PT30M")
        .with_recurrence_rule(RecurrenceRule::new("weekly"));
    series.uid = Some(uid.to_owned());
    series.organizer_calendar_address = Some(VERA.to_owned());
    series.participants = Some(
        [
            (
                "vera".to_owned(),
                json!({"@type": "Participant", "calendarAddress": VERA,
                       "roles": {"owner": true}, "participationStatus": "accepted"}),
            ),
            (
                "olga".to_owned(),
                json!({"@type": "Participant", "calendarAddress": OLGA,
                       "roles": {"attendee": true}, "participationStatus": "needs-action"}),
            ),
        ]
        .into(),
    );
    let _ = other.event_create(&server.account_id(), &series).unwrap();
}

fn occ_reply(uid: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:{uid}\r\nRECURRENCE-ID:{OVERRIDE_RID}\r\n\
         DTSTART:{OVERRIDE_RID}\r\nDTEND:20261109T093000Z\r\n\
         SUMMARY:Weekly Review\r\nORGANIZER:{VERA}\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:{OLGA}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
fn an_answer_that_arrives_two_times_is_not_written_again() {
    let server = MockServer::builder()
        .without_event_source()
        .itip_writer(jmap_ical::scheduling_ical)
        .start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_participant_identity("Olga", OLGA, true);
        account.seed_calendar("Personal", true)
    });
    let uid = "occ-f3@example.com";
    seed_invited_series(&server, &calendar, uid);

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let sync = CalSync::new(client, server.account_id(), calendar).with_server_scheduling(true);

    let sets_before = server
        .method_calls()
        .iter()
        .filter(|m| m.as_str() == "CalendarEvent/set")
        .count();
    faults.on_next("CalendarEvent/set", Fault::DuplicateRequest);
    sync.answer_occurrences(&occ_reply(uid))
        .expect("occurrence reply succeeds")
        .expect("series found");

    let sets_after = server
        .method_calls()
        .iter()
        .filter(|m| m.as_str() == "CalendarEvent/set")
        .count();
    assert_eq!(
        sets_after - sets_before,
        2,
        "the stale second copy of the request must be the last write"
    );
}

#[test]
fn an_answer_with_a_lost_response_is_not_written_again() {
    let server = MockServer::builder()
        .without_event_source()
        .itip_writer(jmap_ical::scheduling_ical)
        .start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_participant_identity("Olga", OLGA, true);
        account.seed_calendar("Personal", true)
    });
    let uid = "occ-f2@example.com";
    seed_invited_series(&server, &calendar, uid);

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let sync = CalSync::new(client, server.account_id(), calendar).with_server_scheduling(true);

    let sets_before = server
        .method_calls()
        .iter()
        .filter(|m| m.as_str() == "CalendarEvent/set")
        .count();
    faults.on_next("CalendarEvent/set", Fault::DropResponse);
    assert!(sync.answer_occurrences(&occ_reply(uid)).is_err());

    sync.answer_occurrences(&occ_reply(uid))
        .expect("retry succeeds")
        .expect("series found");

    let sets_after = server
        .method_calls()
        .iter()
        .filter(|m| m.as_str() == "CalendarEvent/set")
        .count();
    assert_eq!(
        sets_after - sets_before,
        1,
        "the second try writes the answer again"
    );
}
