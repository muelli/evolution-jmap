// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The size limits of an email query. This needs a newer `jmap-mock` than the one on crates.io.

use jmap_blocking::{Client, Credentials};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::mail::{EmailQueryFilter, role};

/// RFC 8621 4.4.1: the size must be at least `minSize` and less than `maxSize`.
#[test]
fn min_size_includes_the_size_and_max_size_does_not() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let id = server.with_account_mut(account_id.clone(), |account| {
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            "Short note",
            "Hi",
            "2026-08-01T10:00:00Z",
        ))
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let size = client
        .email_get(&account_id, std::slice::from_ref(&id), Some(&["size"]))
        .unwrap()[0]
        .size
        .unwrap();
    let count = |filter| {
        client
            .email_query_then_get(&account_id, filter, None, Some(&["id"]))
            .unwrap()
            .len()
    };

    assert_eq!(count(EmailQueryFilter::default().min_size(size)), 1);
    assert_eq!(count(EmailQueryFilter::default().min_size(size + 1)), 0);
    assert_eq!(count(EmailQueryFilter::default().max_size(size)), 0);
    assert_eq!(count(EmailQueryFilter::default().max_size(size + 1)), 1);
}
