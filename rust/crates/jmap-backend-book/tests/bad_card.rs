// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card that does not parse on the server, through a real meta backend and cache.

use eds_sys::e_book_meta_backend_set_sync_tag;
use jmap_backend_book::backend::JmapBookBackend;
use jmap_book_sync::BookSync;
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use serde_json::json;

mod common;
use common::live::LiveBookBackend;
use common::spoil::{Spoil, spoiled_client};

/// A synced book with two cards, now on a connection whose answers `Spoil` changes.
fn two_cached_cards() -> (MockServer, LiveBookBackend, Id, Id, Spoil) {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book, good, bad) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let mut seed = |name: &str, email: &str| {
            let id = account.contact_cards.alloc_id();
            let mut card = ContactCard::simple(book.clone(), name, email);
            card.id = Some(id.clone());
            account.contact_cards.seed_with_id(id.clone(), card);
            id
        };
        let good = seed("Ada Reinsch", "ada@example.com");
        let bad = seed("Ines Tollow", "ines@example.com");
        (book, good, bad)
    });
    let backend = LiveBookBackend::new(&server, &book);
    backend.refresh();
    assert_eq!(backend.cached_contacts().len(), 2);

    let spoil = Spoil::default();
    let sync = BookSync::new(spoiled_client(server.origin(), &spoil), account_id, book);
    // SAFETY: the backend is a live instance of this type.
    unsafe { (*backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
    (server, backend, good, bad, spoil)
}

/// Makes the next refresh list the whole book: the mock cannot calculate changes from this state.
fn force_full_listing(backend: &LiveBookBackend) {
    // SAFETY: a live backend and a NUL-terminated tag.
    unsafe { e_book_meta_backend_set_sync_tag(backend.raw, c"not-a-state".as_ptr()) };
}

#[test]
fn a_full_listing_keeps_the_cached_copy_of_a_card_that_does_not_parse() {
    let (_server, backend, good, bad, spoil) = two_cached_cards();
    let before = backend.cached_contact_vcard(bad.as_str());
    spoil.set(bad.as_str(), "uid", json!(7));
    force_full_listing(&backend);

    backend.refresh();

    let cached = backend.cached_contacts();
    assert!(cached.contains_key(good.as_str()), "{cached:?}");
    assert_eq!(backend.try_cached_contact_vcard(bad.as_str()), Some(before));
}

#[test]
fn a_kept_card_takes_the_server_copy_when_it_parses_again() {
    let (server, backend, _, bad, spoil) = two_cached_cards();
    spoil.set(bad.as_str(), "uid", json!(7));
    force_full_listing(&backend);
    backend.refresh();
    server.with_account_mut(server.account_id(), |account| {
        let card = account.contact_cards.get_mut(&bad).expect("the card");
        card.name.as_mut().expect("a name").full = Some("Ines Tollow-Weber".to_owned());
    });
    spoil.clear();

    force_full_listing(&backend);
    backend.refresh();

    let cached = backend.cached_contact_vcard(bad.as_str());
    assert!(cached.contains("FN:Ines Tollow-Weber"), "{cached}");
}
