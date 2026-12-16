// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Custom Apple `X-ABLabel` labels go through a real JMAP server and come back
//! in the vCard that Evolution reads and exports.
//!
//! ## Running it
//!
//! Use the same environment as `live_server.rs` (see
//! `docs/manual-test-live-server.md`).
//!
//! ```console
//! $ cargo test -p evolution-jmap-book-sync --test live_server_labels -- --ignored
//! ```
//!
//! A test skips (it does not fail) when `JMAP_LIVE_SERVER_WRITE_USER` is unset.

use jmap_book_sync::BookSync;
use jmap_proto::Id;
use jmap_proto::session::CAPABILITY_CONTACTS;
use jmap_test_support::{connect_for_write, unique_suffix};

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn imported_apple_labels_come_back_from_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let verify = connect_for_write().expect("just checked JMAP_LIVE_SERVER_WRITE_USER is set");
    let account_id = client
        .primary_account(CAPABILITY_CONTACTS)
        .expect("the write-test account needs the contacts capability");
    let address_book_id = client
        .address_books(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default address book")
        .id
        .expect("the server named the address book");
    let sync = BookSync::new(client, account_id.clone(), address_book_id);

    let name = format!("agent-booksync-labels-{}", unique_suffix());
    let vcard = format!(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         UID:pas-id-not-a-server-id\r\n\
         FN:{name}\r\n\
         item1.EMAIL;TYPE=INTERNET;TYPE=OTHER:keeper@uni.example\r\n\
         item1.X-ABLabel:Uni\r\n\
         item2.ADR;TYPE=OTHER:;;Main Street 1;Basel;;4000;Switzerland\r\n\
         item2.X-ABLabel:Summer House\r\n\
         item3.X-ABDATE:2019-06-01\r\n\
         item3.X-ABLabel:Graduation\r\n\
         END:VCARD\r\n"
    );
    let saved = sync
        .save_contact(&vcard, None)
        .expect("ContactCard/set create failed against the real server");

    let loaded = sync
        .load_contact(&saved.uid)
        .expect("loading the created card failed");
    for label in ["Uni", "Summer House", "Graduation"] {
        assert!(
            loaded.vcard.contains(&format!(".X-ABLabel:{label}\r\n")),
            "{label} is missing from the vCard read back:\n{}",
            loaded.vcard
        );
    }

    let renamed = loaded.vcard.replace(&name, &format!("{name} renamed"));
    sync.save_contact(&renamed, Some(&saved.uid))
        .expect("ContactCard/set update failed against the real server");
    let fetched = verify
        .contact_get(&account_id, &[Id::from(saved.uid.clone())])
        .expect("ContactCard/get failed against the real server");
    let card = serde_json::to_value(&fetched.list[0]).expect("json");
    assert_eq!(
        card["emails"].as_object().map(|m| m.len()),
        Some(1),
        "{card:#}"
    );
    let email = card["emails"].as_object().unwrap().values().next().unwrap();
    assert_eq!(email["label"], "Uni", "{card:#}");
    let address = card["addresses"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert_eq!(address["label"], "Summer House", "{card:#}");
    assert_eq!(
        card["anniversaries"].as_object().map(|m| m.len()),
        Some(1),
        "{card:#}"
    );

    verify
        .contact_destroy(&account_id, &Id::from(saved.uid))
        .ok();
}
