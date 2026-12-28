// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The read before `remove_component_with` tells which calendars hold the event. When this read
//! fails, the delete fails too: the other calendar keeps the event, and no guest gets a CANCEL.

use std::collections::BTreeMap;

use jmap_cal_sync::{CalSync, Itip};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::calendars::CalendarEvent;
use jmap_test_support::{Fault, FaultTransport};
use serde_json::json;

const OLGA: &str = "mailto:olga@example.com";
const GUS: &str = "mailto:gus@example.com";
const START: &str = "2026-11-02T09:00:00";

#[test]
fn a_delete_whose_read_fails_changes_nothing_and_sends_no_cancel() {
    let server = MockServer::builder()
        .without_event_source()
        .itip_writer(jmap_ical::scheduling_ical)
        .start();
    let (personal, work) = server.with_account_mut(server.account_id(), |account| {
        account.seed_participant_identity("Olga", OLGA, true);
        (
            account.seed_calendar("Personal", true),
            account.seed_calendar("Work", true),
        )
    });
    let other = Client::connect(server.origin(), Credentials::none()).unwrap();

    let mut ev = CalendarEvent::simple(personal.clone(), "Shared Meeting", START, "PT30M");
    ev.uid = Some("shared-meeting@example.com".to_owned());
    ev.organizer_calendar_address = Some(OLGA.to_owned());
    ev.calendar_ids = Some(BTreeMap::from([
        (personal.clone(), true),
        (work.clone(), true),
    ]));
    ev.participants = Some(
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
    let id = other
        .event_create(&server.account_id(), &ev)
        .unwrap()
        .id
        .unwrap();

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let sync =
        CalSync::new(client, server.account_id(), personal.clone()).with_server_scheduling(true);
    // The calendars of the event, and the number of scheduling messages.
    let stored = || {
        server.with_account(server.account_id(), |account| {
            let event = account.calendar_events.get(&id);
            (
                event.and_then(|event| event.calendar_ids.clone()),
                account.scheduling_outbox.len(),
            )
        })
    };

    for (number, fault) in [
        Fault::DropRequest,
        Fault::DropResponse,
        Fault::TruncateResponse { keep_bytes: None },
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    ]
    .into_iter()
    .enumerate()
    {
        for itip in [Itip::Send, Itip::Suppress] {
            faults.on_next("CalendarEvent/get", fault.clone());
            let removed = sync.remove_component_with(id.as_str(), itip);
            assert!(removed.is_err(), "fault {number}");
            let both = BTreeMap::from([(personal.clone(), true), (work.clone(), true)]);
            assert_eq!(stored(), (Some(both), 0), "fault {number}");
        }
    }

    sync.remove_component_with(id.as_str(), Itip::Send).unwrap();
    assert_eq!(stored(), (Some(BTreeMap::from([(work, true)])), 0));
}
