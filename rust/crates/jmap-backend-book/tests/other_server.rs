// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user changes the server of an account, and EDS keeps the cache of the address book.

mod common;

use common::live::LiveBookBackend;
use jmap_backend_book::backend::JmapBookBackend;
use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;

/// A server with one contact. The ids and the state are equal for each server.
fn server_with(name: &str) -> (MockServer, Id) {
    let server = MockServer::builder().start();
    let book_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_address_book("Personal", true)
    });
    let card = ContactCard::simple(book_id.clone(), name, "a@example.com");
    client(&server)
        .contact_create(&server.account_id(), &card)
        .expect("the server made the card");
    (server, book_id)
}

fn client(server: &MockServer) -> Client {
    Client::connect(server.origin(), Credentials::none()).expect("client connect")
}

fn connect(backend: &LiveBookBackend, server: &MockServer, book_id: &Id) {
    let sync = BookSync::new(client(server), server.account_id(), book_id.clone());
    // SAFETY: a live instance of `JmapBookBackend`.
    unsafe { (*backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
}

fn assert_only(backend: &LiveBookBackend, name: &str) {
    let contacts = backend.cached_contacts();
    assert_eq!(contacts.len(), 1, "{contacts:#?}");
    assert!(
        contacts.values().all(|vcard| vcard.contains(name)),
        "{contacts:#?}"
    );
}

#[test]
fn the_contacts_of_the_old_server_go_after_a_change_of_the_server() {
    let (old, old_book) = server_with("Alice Adams");
    let (new, new_book) = server_with("Zoe Zimmer");
    assert_eq!(old_book, new_book, "the servers must give equal ids");
    let backend = LiveBookBackend::new(&old, &old_book);
    backend.refresh();
    assert_only(&backend, "Alice Adams");

    connect(&backend, &new, &new_book);
    backend.refresh();
    assert_only(&backend, "Zoe Zimmer");

    // The next refresh asks only for the changes again.
    let card = ContactCard::simple(new_book.clone(), "Yann Young", "y@example.com");
    client(&new)
        .contact_create(&new.account_id(), &card)
        .expect("the server made the card");
    backend.refresh();
    assert_eq!(backend.cached_contacts().len(), 2);
}
