// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The first list of an address book needs one request for the state, the ids and the first page.

use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;

#[test]
fn the_first_list_of_an_address_book_needs_one_request() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let collection = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let sync = BookSync::new(client, account_id, collection);
    for n in 0..5 {
        sync.save_contact(
            &format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:card-{n}\r\nFN:Card {n}\r\nEND:VCARD\r\n"),
            None,
        )
        .unwrap();
    }
    let before = server.api_requests();

    let (state, listed) = sync.list_existing().unwrap();

    assert_eq!(server.api_requests() - before, 1);
    assert_eq!(listed.len(), 5);
    let changes = sync.get_changes(&state).unwrap();
    assert!(changes.changed.is_empty() && changes.removed.is_empty());
}
