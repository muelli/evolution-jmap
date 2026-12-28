// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests `BookSync::save_contact` and `remove_contact` against a real JMAP
//! server. `EBookMetaBackendSync::save_contact_sync` and `remove_contact_sync`
//! call these functions.
//!
//! `jmap-client/tests/live_server.rs` proves the `ContactCard/set` round trip
//! against real Stalwart through `Client` directly, but it does not use
//! `BookSync`. This file tests the vCard-to-`ContactCard` mapping
//! (`jmap_vcard::vcard_to_card`) and the create-or-update decision of
//! `save_contact`. `tests/save.rs` tests the same functions against
//! `jmap-mockd`. This file is the live-server counterpart and follows the
//! recipe of `jmap-cal-sync/tests/live_server.rs`.
//!
//! ## Running it
//!
//! Use the same environment as the live-server test of `jmap-cal-sync` (see
//! `docs/manual-test-live-server.md`). Set `JMAP_LIVE_SERVER_URL`,
//! `JMAP_LIVE_SERVER_WRITE_USER` and `JMAP_LIVE_SERVER_WRITE_PASSWORD`, then
//! run:
//!
//! ```console
//! $ cargo test -p evolution-jmap-book-sync -- --ignored
//! ```
//!
//! This crate has no `live-server` feature, as in `jmap-cal-sync`. `#[ignore]`
//! keeps the tests out of a plain `cargo test`.
//!
//! A test skips (it does not fail) when `JMAP_LIVE_SERVER_WRITE_USER` is unset.

use jmap_book_sync::{BookSync, CreateAttempt};
use jmap_proto::session::CAPABILITY_CONTACTS;
use jmap_test_support::{connect_for_write, unique_suffix};

/// Saves a new vCard, changes its name (as Evolution does on a contact rename),
/// then removes it. Confirms each step through `list_existing` or
/// `load_contact`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn saving_then_removing_a_contact_round_trips_through_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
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

    let sync = BookSync::new(client, account_id, address_book_id);

    let name = format!("agent-booksync-{}", unique_suffix());
    let vcard = format!(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         UID:pas-id-not-a-server-id\r\n\
         FN:{name}\r\n\
         N:{name};;;;\r\n\
         END:VCARD\r\n"
    );
    let saved = sync
        .save_contact(&vcard, None)
        .expect("ContactCard/set create failed against the real server");
    assert_ne!(
        saved.uid, "pas-id-not-a-server-id",
        "the locally invented UID must not be sent as the JMAP id"
    );
    assert!(
        saved.vcard.contains(&name),
        "the created card should carry the name we sent: {}",
        saved.vcard
    );

    let (_, existing) = sync.list_existing().expect("listing the book failed");
    assert!(
        existing.iter().any(|contact| contact.uid == saved.uid),
        "the newly created card should be listed in its address book"
    );

    let new_name = format!("{name}-renamed");
    let edited_vcard = vcard.replacen(&name, &new_name, 2);
    let updated = sync
        .save_contact(&edited_vcard, Some(&saved.uid))
        .expect("ContactCard/set update failed against the real server");
    assert_eq!(updated.uid, saved.uid, "an edit must not change the id");
    let reloaded = sync
        .load_contact(&saved.uid)
        .expect("loading the edited card failed");
    assert!(
        reloaded.vcard.contains(&new_name),
        "the edit should be visible on reload: {}",
        reloaded.vcard
    );

    sync.remove_contact(&saved.uid)
        .expect("ContactCard/set destroy failed against the real server");
    let (_, remaining) = sync
        .list_existing()
        .expect("listing the book failed after removal");
    assert!(
        !remaining.iter().any(|contact| contact.uid == saved.uid),
        "the removed card should no longer be listed"
    );
}

/// The answer to a create got lost, so the client sends the contact again.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_second_try_finds_the_card_of_the_first_one() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client.primary_account(CAPABILITY_CONTACTS).unwrap();
    let books = client.address_books(&account_id).unwrap();
    let book_id = books.into_iter().next().unwrap().id.unwrap();
    let sync = BookSync::new(client, account_id, book_id);
    let name = format!("agent-booksync-{}", unique_suffix());
    let vcard = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-1\r\nFN:{name}\r\nN:{name};;;;\r\nEND:VCARD\r\n"
    );
    let mut attempt = CreateAttempt::first();
    let first = sync.create_contact(&vcard, &attempt).unwrap();
    attempt.again = true;

    let second = sync.create_contact(&vcard, &attempt);
    attempt.same = true;
    let third = sync.create_contact(&vcard, &attempt);

    let (_, listed) = sync.list_existing().unwrap();
    let made: Vec<_> = listed
        .iter()
        .filter(|contact| contact.vcard.contains(&name))
        .collect();
    for contact in &made {
        sync.remove_contact(&contact.uid).unwrap();
    }
    assert_eq!(second.unwrap().uid, first.uid);
    assert_eq!(third.unwrap().uid, first.uid);
    assert_eq!(made.len(), 1);
}
