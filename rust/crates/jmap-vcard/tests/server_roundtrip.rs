// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Test round-trip mapping with mock server responses.

use std::env;

use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::contacts::ContactCard;
use jmap_vcard::{VENDOR_ORPHAN_GROUPS, card_to_vcard, vcard_to_card};
use serde_json::json;

/// Keep stable IDs and map keys across a server update cycle.
#[test]
fn a_stored_card_survives_the_trip_through_vcard() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .seed_address_book("Personal", true)
    };
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let stored = client
        .contact_create(
            &account_id,
            &ContactCard::simple(book, "Vera Oldenburg", "vera@example.com"),
        )
        .unwrap();
    let id = stored.id.clone().expect("server assigned id");

    let vcard = card_to_vcard(&stored);
    assert!(vcard.contains(&format!("\r\nUID:{id}\r\n")), "{vcard}");
    assert!(vcard.contains("\r\nFN:Vera Oldenburg\r\n"), "{vcard}");
    assert!(vcard.contains("vera@example.com"), "{vcard}");
    assert!(
        vcard.contains(&format!(
            "\r\nX-JMAP-UID:{}\r\n",
            stored.uid.as_ref().unwrap()
        )),
        "{vcard}"
    );

    let back = vcard_to_card(&vcard).expect("parse");
    assert_eq!(back.id, stored.id);
    assert_eq!(back.uid, stored.uid);
    let key = back.emails.as_ref().unwrap().keys().next().unwrap().clone();
    assert_eq!(stored.emails.as_ref().unwrap().keys().next(), Some(&key));

    client
        .contact_update(
            &account_id,
            &id,
            json!({format!("emails/{key}/address"): "vera@example.org"}),
        )
        .unwrap();

    let updated = client.contact_get(&account_id, &[id]).unwrap();
    let emails = updated.list[0].emails.as_ref().unwrap();
    assert_eq!(emails.len(), 1, "patched in place, not appended");
    assert_eq!(emails[&key].address, "vera@example.org");
}

/// An orphan `X-ABLabel` or `X-ABADR` group (its companion property already
/// gone) keeps its text through a `ContactCard/set` and `/get` round trip.
#[test]
fn an_orphan_label_group_survives_the_mock_server() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .seed_address_book("Personal", true)
    };
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Pat Orphan\r\n",
        "item1.X-ABLabel:Orphan Label Text\r\n",
        "item2.X-ABADR:Orphan Formatted Address\r\n",
        "END:VCARD\r\n",
    );
    let mut card = vcard_to_card(vcard).expect("parse");
    card.address_book_ids = Some([(book, true)].into());

    let stored = client.contact_create(&account_id, &card).unwrap();
    let id = stored.id.clone().expect("server assigned id");

    let fetched = client.contact_get(&account_id, &[id]).unwrap();
    let back = &fetched.list[0];
    assert_eq!(
        back.extra.get(VENDOR_ORPHAN_GROUPS),
        card.extra.get(VENDOR_ORPHAN_GROUPS),
        "the mock server keeps the vendor extra across set and get"
    );

    let round = card_to_vcard(back);
    assert!(round.contains("X-ABLabel:Orphan Label Text"), "{round}");
    assert!(
        round.contains("X-ABADR:Orphan Formatted Address"),
        "{round}"
    );
}

/// The same shapes against a real server.
///
/// Real Stalwart (0.16) refuses a `ContactCard/set create` that carries a
/// vendor property it does not recognize, with `invalidProperties` naming it
/// (confirmed here). `jmap_book_sync::save_contact` already retries such a
/// create once with the refused vendor properties removed
/// (`drop_refused_vendor_extras`), the same way it already does for the
/// group-card vendor extras. So the orphan text still reaches Evolution's own
/// vCard text on this process (`card_to_vcard`); it does not reach a strict
/// real server. This mirrors the existing `VENDOR_BARE_MEMBERS` and
/// `VENDOR_MEMBER_DETAILS` behavior, not a regression.
///
/// Set `JMAP_LIVE_SERVER_URL`, `JMAP_LIVE_SERVER_WRITE_USER` and
/// `JMAP_LIVE_SERVER_WRITE_PASSWORD` to run it:
/// `cargo test -p evolution-jmap-vcard --test server_roundtrip -- --ignored`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_orphan_label_group_is_refused_then_dropped_by_a_live_server() {
    let Ok(user) = env::var("JMAP_LIVE_SERVER_WRITE_USER") else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER not set: skipping the live orphan group test");
        return;
    };
    let password = env::var("JMAP_LIVE_SERVER_WRITE_PASSWORD")
        .expect("JMAP_LIVE_SERVER_WRITE_USER is set but JMAP_LIVE_SERVER_WRITE_PASSWORD is not");
    let origin = env::var("JMAP_LIVE_SERVER_URL")
        .expect("set JMAP_LIVE_SERVER_URL alongside JMAP_LIVE_SERVER_WRITE_USER");

    let client = Client::connect(&origin, Credentials::basic(user, password))
        .expect("could not fetch session document");
    let account_id = client
        .primary_account(jmap_proto::session::CAPABILITY_CONTACTS)
        .expect("primary contacts account");
    let books = client.address_books(&account_id).expect("address books");
    let book = match books.into_iter().find_map(|book| book.id) {
        Some(id) => id,
        None => {
            let created = client
                .address_book_create(
                    &account_id,
                    &jmap_proto::contacts::AddressBook::new("agent-vcard-orphan-test"),
                )
                .expect("create an address book");
            created.id.expect("server assigned id")
        }
    };

    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Pat Orphan\r\n",
        "item1.X-ABLabel:Orphan Label Text\r\n",
        "item2.X-ABADR:Orphan Formatted Address\r\n",
        "END:VCARD\r\n",
    );
    let mut card = vcard_to_card(vcard).expect("parse");
    card.address_book_ids = Some([(book, true)].into());
    assert!(card.extra.contains_key(VENDOR_ORPHAN_GROUPS));

    let error = client
        .contact_create(&account_id, &card)
        .expect_err("a real server refuses the unrecognized vendor property");
    let jmap_client::Error::Set(set_error) = &error else {
        panic!("expected a Set error, got {error}");
    };
    assert_eq!(
        set_error.error_type,
        jmap_proto::error::set::INVALID_PROPERTIES
    );
    assert_eq!(
        set_error.properties.as_deref(),
        Some([VENDOR_ORPHAN_GROUPS.to_owned()].as_slice())
    );

    // The same fallback `jmap_book_sync::save_contact` already applies.
    card.extra.remove(VENDOR_ORPHAN_GROUPS);
    let stored = client
        .contact_create(&account_id, &card)
        .expect("the retry without the refused vendor property succeeds");
    client
        .contact_destroy(&account_id, &stored.id.expect("server assigned id"))
        .unwrap();
}
