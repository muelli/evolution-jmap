// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The read before `remove_contact` tells which address books hold the card. When this read
//! fails, the removal fails too, and a later try takes the card out of its own book only.

use std::collections::BTreeMap;

use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::contacts::ContactCard;
use jmap_test_support::{Fault, FaultTransport};

#[test]
fn a_removal_whose_read_fails_changes_nothing() {
    let server = MockServer::builder().without_event_source().start();
    let (personal, work) = server.with_account_mut(server.account_id(), |account| {
        (
            account.seed_address_book("Personal", true),
            account.seed_address_book("Work", true),
        )
    });
    let other = Client::connect(server.origin(), Credentials::none()).unwrap();

    let mut card = ContactCard::simple(personal.clone(), "Shared Person", "shared@example.com");
    card.address_book_ids = Some(BTreeMap::from([
        (personal.clone(), true),
        (work.clone(), true),
    ]));
    let id = other
        .contact_create(&server.account_id(), &card)
        .unwrap()
        .id
        .unwrap();

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let sync = BookSync::new(client, server.account_id(), personal.clone());
    let books = || -> Vec<_> {
        let cards = other.contact_cards(&server.account_id()).unwrap();
        cards
            .into_iter()
            .map(|card| card.address_book_ids.unwrap())
            .collect()
    };

    for (number, fault) in [
        Fault::DropRequest,
        Fault::DropResponse,
        Fault::TruncateResponse { keep_bytes: None },
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    ]
    .into_iter()
    .enumerate()
    {
        faults.on_next("ContactCard/get", fault.clone());
        assert!(sync.remove_contact(id.as_str()).is_err(), "fault {number}");
        assert_eq!(
            books(),
            [BTreeMap::from([
                (personal.clone(), true),
                (work.clone(), true)
            ])],
            "fault {number}"
        );
    }

    sync.remove_contact(id.as_str()).unwrap();
    assert_eq!(books(), [BTreeMap::from([(work, true)])]);
}
