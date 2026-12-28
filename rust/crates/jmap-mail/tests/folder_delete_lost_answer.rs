// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A second delete of a folder that the server does not have any more.
//!
//! The first delete can reach the server and lose its answer. The second one
//! then gets `notFound`. The folder must leave the held listing.

use jmap_client::{Client, Credentials};
use jmap_mail::manage;
use jmap_mail::store::JmapStore;
use jmap_mail_sync::MailSync;
use jmap_mock::MockServer;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultTransport};

#[test]
fn a_second_delete_after_a_lost_answer_removes_the_folder() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Temp", None);
    }

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    let store = JmapStore::detached();
    store.store_connection(MailSync::new(client, account_id));
    let _ = store.folders(0).expect("initial folder listing");
    assert!(store.held_folders().unwrap().find("Temp").is_some());

    faults.on_next("Mailbox/set", Fault::DropResponse);
    assert!(manage::delete_folder(&store, "Temp").is_err());

    manage::delete_folder(&store, "Temp").expect("the folder is gone");
    assert!(store.held_folders().unwrap().find("Temp").is_none());
}
