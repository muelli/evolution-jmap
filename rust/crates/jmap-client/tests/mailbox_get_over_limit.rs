// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `Mailbox/get` for an account with more mailboxes than `maxObjectsInGet`.
//!
//! RFC 8620 section 5.1 returns all records for `ids: null` only when their
//! number does not exceed `maxObjectsInGet`. Stalwart refuses the call with
//! `requestTooLarge` over 500 mailboxes.

use jmap_blocking::{Client, Credentials};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::session::CAPABILITY_PRINCIPALS;

const MAILBOXES: usize = 7;

fn server(builder: MockServerBuilder) -> MockServer {
    let server = builder
        .objects_in_get(2)
        .query_page_size(3)
        .mailbox_get_refuses_all_over_limit()
        .start();
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&account_id).unwrap();
    for index in 0..MAILBOXES {
        account.seed_mailbox(&format!("Folder {index}"), None);
    }
    drop(state);
    server
}

fn assert_lists_every_mailbox(server: &MockServer) {
    let account_id = server.account_id();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let expected = server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account_id)
        .unwrap()
        .mailboxes
        .iter()
        .count();
    assert!(expected > 2, "the account must exceed maxObjectsInGet");

    let response = client
        .mailbox_get(&account_id)
        .expect("Mailbox/get over maxObjectsInGet failed");
    assert_eq!(response.list.len(), expected, "{:?}", response.list);

    let created = client
        .mailbox_create(&account_id, &jmap_proto::mail::Mailbox::new("Later"))
        .unwrap();
    let changes = client
        .changes(&account_id, "Mailbox", &response.state)
        .unwrap();
    assert_eq!(changes.created, vec![created.id.unwrap()]);
}

#[test]
fn an_account_over_max_objects_in_get_lists_every_mailbox() {
    assert_lists_every_mailbox(&server(MockServer::builder()));
}

#[test]
fn an_account_over_max_objects_in_get_lists_every_mailbox_without_sharing() {
    assert_lists_every_mailbox(&server(
        MockServer::builder().without_capability(CAPABILITY_PRINCIPALS),
    ));
}
