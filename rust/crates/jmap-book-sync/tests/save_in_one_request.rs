// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save reads the stored card in the request of the write (RFC 8620 §3.7), so it does not wait
//! for the server one more time.

use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::Id;

const NEW_CONTACT: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:4f1c6a52-8a0b-4d6e-9a53-0d7f5a3f2b11\r\n\
FN:Vera Oldenburg\r\n\
N:Oldenburg;Vera;;;\r\n\
EMAIL;TYPE=WORK:vera@example.com\r\n\
END:VCARD\r\n";

struct Fixture {
    server: MockServer,
    sync: BookSync,
    other_book: Id,
}

fn fixture(server: MockServerBuilder) -> Fixture {
    let server = server.start();
    let account_id = server.account_id();
    let (book, other_book) = server.with_account_mut(account_id.clone(), |account| {
        (
            account.seed_address_book("Personal", true),
            account.seed_address_book("Work", false),
        )
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    Fixture {
        sync: BookSync::new(client, account_id, book),
        server,
        other_book,
    }
}

impl Fixture {
    /// The number of requests that `action` sends, with its result.
    fn count<T>(&self, action: impl FnOnce(&BookSync) -> T) -> (usize, T) {
        let before = self.server.api_requests();
        let result = action(&self.sync);
        (self.server.api_requests() - before, result)
    }
}

#[test]
fn a_new_contact_is_stored_and_read_in_one_request() {
    // The answer to the create has only the id, so the text can only come from the read.
    let fixture = fixture(MockServer::builder().terse_contact_create());

    let (requests, saved) = fixture.count(|sync| sync.save_contact(NEW_CONTACT, None).unwrap());

    assert_eq!(requests, 1);
    let loaded = fixture.sync.load_contact(&saved.uid).unwrap();
    assert_eq!(saved.vcard, loaded.vcard);
    assert_eq!(saved.revision, loaded.revision);
}

#[test]
fn a_changed_contact_is_stored_and_read_in_one_request() {
    let fixture = fixture(MockServer::builder());
    let saved = fixture.sync.save_contact(NEW_CONTACT, None).unwrap();
    let edited = saved.vcard.replace("vera@example.com", "vera@example.net");

    let (requests, changed) =
        fixture.count(|sync| sync.save_contact(&edited, Some(&saved.uid)).unwrap());

    // The first request reads the card that the patch is for.
    assert_eq!(requests, 2);
    assert!(changed.vcard.contains("vera@example.net"));
    assert_eq!(
        changed.revision,
        fixture.sync.load_contact(&saved.uid).unwrap().revision
    );
}

#[test]
fn a_server_that_takes_one_call_in_a_request_gets_the_read_on_its_own() {
    let fixture = fixture(MockServer::builder().calls_in_request(1));

    let (requests, saved) = fixture.count(|sync| sync.save_contact(NEW_CONTACT, None).unwrap());

    assert_eq!(requests, 2);
    assert!(saved.vcard.contains("vera@example.com"));
}

#[test]
fn a_different_card_with_the_same_uid_is_not_taken_for_the_new_one() {
    let fixture = fixture(MockServer::builder());
    let older = BookSync::new(
        Client::connect(fixture.server.origin(), Credentials::none()).unwrap(),
        fixture.server.account_id(),
        fixture.other_book.clone(),
    )
    .save_contact(
        &NEW_CONTACT.replace("Vera Oldenburg", "Somebody Else"),
        None,
    )
    .unwrap();

    let saved = fixture.sync.save_contact(NEW_CONTACT, None).unwrap();

    assert_ne!(saved.uid, older.uid);
    assert!(saved.vcard.contains("FN:Vera Oldenburg"));
}
