// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The first list of a calendar needs one request for the state, the ids and the first page.

use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;

#[test]
fn the_first_list_of_a_calendar_needs_one_request() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let collection = server.with_account_mut(account_id.clone(), |account| {
        account.seed_calendar("Personal", true)
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let sync = CalSync::new(client, account_id, collection);
    for n in 0..5 {
        sync.save_component(&format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:event-{n}\r\nSUMMARY:Event {n}\r\n\
             DTSTART:20270105T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ), None)
            .unwrap();
    }
    let before = server.api_requests();

    let (state, listed) = sync.list_existing().unwrap();

    assert_eq!(server.api_requests() - before, 1);
    assert_eq!(listed.len(), 5);
    let changes = sync.get_changes(&state).unwrap();
    assert!(changes.changed.is_empty() && changes.removed.is_empty());
}
