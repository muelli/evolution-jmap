// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A second try to create a contact, when the answer to the first one got lost.

use jmap_book_sync::{BookSync, CreateAttempt};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;

const NEW_CONTACT: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:pas-id-68A2F1C400000000\r\n\
FN:Vera Oldenburg\r\n\
N:Oldenburg;Vera;;;\r\n\
EMAIL;TYPE=WORK:vera@example.com\r\n\
END:VCARD\r\n";

fn start() -> (MockServer, Client, [Id; 2]) {
    let server = MockServer::builder().start();
    let books = server.with_account_mut(server.account_id(), |account| {
        [("Personal", true), ("Work", false)]
            .map(|(name, default)| account.seed_address_book(name, default))
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    (server, client, books)
}

fn sync(server: &MockServer, book: &Id) -> BookSync {
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    BookSync::new(client, server.account_id(), book.clone())
}

fn cards(server: &MockServer, client: &Client) -> Vec<ContactCard> {
    client.contact_cards(&server.account_id()).unwrap()
}

#[test]
fn a_second_try_finds_the_card_of_the_first_one() {
    let (server, client, [book, _]) = start();
    let sync = sync(&server, &book);
    let mut attempt = CreateAttempt::first();
    let first = sync.create_contact(NEW_CONTACT, &attempt).unwrap();
    attempt.again = true;

    let second = sync.create_contact(NEW_CONTACT, &attempt).unwrap();

    assert_eq!(second, first);
    let edited = NEW_CONTACT.replace("vera@", "vera.oldenburg@");
    let third = sync.create_contact(&edited, &attempt).unwrap();
    assert_eq!(third.uid, first.uid);
    assert!(third.vcard.contains("vera.oldenburg@example.com"));
    let cards = cards(&server, &client);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].uid.as_deref(), Some(attempt.uid.as_str()));
}

#[test]
fn a_second_try_does_not_take_the_card_of_another_address_book() {
    let (server, client, [book, other]) = start();
    let mut attempt = CreateAttempt::first();
    let elsewhere = sync(&server, &other)
        .create_contact(NEW_CONTACT, &attempt)
        .unwrap();
    attempt.again = true;

    let here = sync(&server, &book)
        .create_contact(NEW_CONTACT, &attempt)
        .unwrap();

    assert_ne!(here.uid, elsewhere.uid);
    assert_eq!(cards(&server, &client).len(), 2);
}
