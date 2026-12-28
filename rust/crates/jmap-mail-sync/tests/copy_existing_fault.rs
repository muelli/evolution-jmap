// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A fault while the client files the message that `Email/copy` names.
//!
//! `alreadyExists` (RFC 8621 §4.7) names a message that the account has. A
//! dropped connection in the next request must not start the path that uploads
//! the message: the account would get a second copy.

use jmap_client::{Client, Credentials};
use jmap_mail_sync::{Filing, MailSync, OtherAccount};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultTransport};

#[test]
fn a_fault_while_filing_the_existing_message_makes_no_second_copy() {
    for (label, fault) in [
        ("DropRequest", Fault::DropRequest),
        ("DropResponse", Fault::DropResponse),
        (
            "ProxyHtmlError 503",
            Fault::ProxyHtmlError {
                status: 503,
                forward_first: false,
            },
        ),
    ] {
        let server = MockServer::builder().start();
        let primary = server.account_id();
        let shared = Id::new("A2");
        let (shared_archive, uid, existing_id) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let inbox = state
                .account_mut(&primary)
                .unwrap()
                .seed_mailbox("Inbox", Some(role::INBOX));
            let uid = state
                .account_mut(&primary)
                .unwrap()
                .seed_email(EmailSeed::new(
                    inbox,
                    ("Alice", "alice@example.com"),
                    "Copy me",
                    "Original body",
                    "2026-12-27T12:00:00Z",
                ));

            let sharer = state.add_account(shared.clone(), "Shared");
            sharer.is_personal = false;
            let shared_inbox = sharer.seed_mailbox("Inbox", Some(role::INBOX));
            let shared_archive = sharer.seed_mailbox("Archive", None);
            let existing_id = sharer.seed_email(EmailSeed::new(
                shared_inbox,
                ("Alice", "alice@example.com"),
                "Copy me",
                "Original body",
                "2026-12-27T12:00:00Z",
            ));
            (shared_archive, uid, existing_id)
        };
        {
            let state = server.state();
            state.lock().unwrap().email_copy_already_exists = Some(existing_id.clone());
        }

        let transport = FaultTransport::new();
        let faults = transport.handle();
        let client = Client::builder()
            .transport(transport)
            .connect(server.origin(), Credentials::none())
            .expect("connected");
        let sync = MailSync::new(client, primary.clone());

        faults.on_next("Email/set", fault);
        let filing = Filing::copied_into(shared_archive)
            .into_other_account(OtherAccount::Shared(shared.clone()));
        sync.transfer_as(&primary, &uid, &filing)
            .expect_err("the fault ends the transfer");

        let shared_email_count = {
            let state = server.state();
            let state = state.lock().unwrap();
            state.account(&shared).unwrap().emails.iter().count()
        };
        assert_eq!(shared_email_count, 1, "{label}: a second copy");

        let filed = sync.transfer_as(&primary, &uid, &filing);
        assert_eq!(filed.expect("the retry files it"), existing_id, "{label}");
    }
}
