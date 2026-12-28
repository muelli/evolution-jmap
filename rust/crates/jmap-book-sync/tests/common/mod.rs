// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A mock server with two address books, so tests can observe "only this book".

// Each test binary compiles this module separately and uses a subset of it.
#![allow(dead_code)]

pub mod blob_faults;
pub mod faults;
pub mod race;
pub mod spoil;

use std::collections::BTreeMap;

use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use serde_json::Value;

pub struct Fixture {
    pub server: MockServer,
    pub account_id: Id,
    pub ours: Id,
    pub theirs: Id,
}

impl Fixture {
    pub fn start() -> Self {
        Self::start_with(MockServer::builder())
    }

    /// As [`Fixture::start`], on a server `builder` has configured.
    pub fn start_with(builder: MockServerBuilder) -> Self {
        let server = builder.start();
        let account_id = server.account_id();
        let (ours, theirs) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            (
                account.seed_address_book("Personal", true),
                account.seed_address_book("Shared", false),
            )
        };
        Self {
            server,
            account_id,
            ours,
            theirs,
        }
    }

    pub fn client(&self) -> Client {
        Client::connect(self.server.origin(), Credentials::none()).unwrap()
    }

    /// A [`BookSync`] over the "Personal" book.
    pub fn sync(&self) -> BookSync {
        self.sync_with(self.client())
    }

    /// A [`BookSync`] over the "Personal" book, using `client` instead of a
    /// plain connection. Lets a test gate the client's transport.
    pub fn sync_with(&self, client: Client) -> BookSync {
        BookSync::new(client, self.account_id.clone(), self.ours.clone())
    }

    /// Create a card directly, bypassing the code under test.
    pub fn seed(&self, book: &Id, full_name: &str, email: &str) -> Id {
        self.client()
            .contact_create(
                &self.account_id,
                &ContactCard::simple(book.clone(), full_name, email),
            )
            .unwrap()
            .id
            .expect("server assigned id")
    }

    /// Patch a card directly, bypassing the code under test.
    pub fn patch(&self, id: &Id, patch: Value) {
        self.client()
            .contact_update(&self.account_id, id, patch)
            .unwrap();
    }

    pub fn card(&self, id: &Id) -> ContactCard {
        self.client()
            .contact_get(&self.account_id, std::slice::from_ref(id))
            .unwrap()
            .list
            .into_iter()
            .next()
            .expect("card exists")
    }

    /// Remove a stored card's `id`. This simulates a server that violates
    /// RFC 8620 §5.1: `ContactCard/get` returns a matched record with no id.
    pub fn strip_id(&self, id: &Id) {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        account.contact_cards.get_mut(id).expect("card exists").id = None;
    }

    /// Overwrite a card's `addressBookIds` in the store, as an update from a different client.
    /// This gives a state that a conforming server never sends (RFC 9610 gives
    /// every present value as `true`). The store still logs the change for `ContactCard/changes`.
    pub fn set_address_book_ids(&self, id: &Id, address_book_ids: BTreeMap<Id, bool>) {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        account.contact_cards.transaction(|txn| {
            let mut card = txn.get(id).expect("the seeded card").clone();
            card.address_book_ids = Some(address_book_ids);
            txn.update(id, card);
        });
    }
}
