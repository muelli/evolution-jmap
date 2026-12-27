// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user removes a member of a contact list. When the lookup of that member fails, the save
//! fails too: it must not take the member for one that the user could not see.

use std::collections::BTreeMap;

use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::contacts::ContactCard;
use jmap_test_support::{Fault, FaultTransport};

#[test]
fn a_save_whose_member_lookup_fails_does_not_put_the_removed_member_back() {
    let server = MockServer::builder().without_event_source().start();
    let book_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_address_book("Personal", true)
    });
    let other = Client::connect(server.origin(), Credentials::none()).unwrap();

    let alice = other
        .contact_create(
            &server.account_id(),
            &ContactCard::simple(book_id.clone(), "Alice", "alice@example.com"),
        )
        .unwrap();
    let bob = other
        .contact_create(
            &server.account_id(),
            &ContactCard::simple(book_id.clone(), "Bob", "bob@example.com"),
        )
        .unwrap();
    let mut group = ContactCard::simple(book_id.clone(), "Team", "team@example.com");
    group.kind = Some("group".to_owned());
    group.members = Some(BTreeMap::from([
        (alice.uid.clone().unwrap(), true),
        (bob.uid.clone().unwrap(), true),
    ]));
    let group_id = other
        .contact_create(&server.account_id(), &group)
        .unwrap()
        .id
        .unwrap();

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let sync = BookSync::new(client, server.account_id(), book_id);

    let edited_vcard = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{}\r\nFN:Team\r\nX-EVOLUTION-LIST:TRUE\r\n\
         EMAIL;X-EVOLUTION-DEST-CONTACT-UID={}:alice@example.com\r\nEND:VCARD\r\n",
        group_id.as_str(),
        alice.id.as_ref().unwrap().as_str()
    );
    let members = || {
        let ids = std::slice::from_ref(&group_id);
        let mut cards = other.contact_get(&server.account_id(), ids).unwrap().list;
        cards.remove(0).members.unwrap_or_default()
    };

    let before = members();
    for method in ["ContactCard/query", "ContactCard/get"] {
        // The first two reads are of the list and of the member that stays.
        let call = if method == "ContactCard/get" { 3 } else { 1 };
        faults.on_call(method, call, Fault::DropRequest);
        let saved = sync.save_contact(&edited_vcard, Some(group_id.as_str()));
        assert!(saved.is_err(), "{method}: {saved:?}");
        assert_eq!(members(), before, "{method}");
    }

    sync.save_contact(&edited_vcard, Some(group_id.as_str()))
        .unwrap();
    assert_eq!(members(), BTreeMap::from([(alice.uid.unwrap(), true)]));
}
