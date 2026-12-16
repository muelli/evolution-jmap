// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests a File under edit (`X-EVOLUTION-FILE-AS`) against a real JMAP server.
//!
//! The save patches `name/fileAs`, a member that RFC 9553 does not define.
//! This test confirms that a real server accepts the patch and gives the value
//! back.
//!
//! ## Running it
//!
//! Use the same environment as `live_server.rs` (see
//! `docs/manual-test-live-server.md`).
//!
//! ```console
//! $ cargo test -p evolution-jmap-book-sync --test live_server_file_as -- --ignored
//! ```
//!
//! A test skips (it does not fail) when `JMAP_LIVE_SERVER_WRITE_USER` is unset.

use jmap_book_sync::BookSync;
use jmap_proto::session::CAPABILITY_CONTACTS;
use jmap_test_support::{connect_for_write, unique_suffix};

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_file_under_edit_comes_back_from_the_real_server() {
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

    let surname = format!("agentfileas{}", unique_suffix());
    let vcard = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Cara {surname}\r\nN:{surname};Cara;;;\r\nEND:VCARD\r\n"
    );
    let saved = sync
        .save_contact(&vcard, None)
        .expect("ContactCard/set create failed against the real server");
    let derived = format!("X-EVOLUTION-FILE-AS:{surname}\\, Cara");
    assert!(saved.vcard.contains(&derived), "vcard: {}", saved.vcard);

    let edited = saved
        .vcard
        .replace(&derived, "X-EVOLUTION-FILE-AS:Cara the Tester");
    sync.save_contact(&edited, Some(&saved.uid))
        .expect("ContactCard/set update failed against the real server");

    let loaded = sync.load_contact(&saved.uid).unwrap();
    assert!(
        loaded.vcard.contains("X-EVOLUTION-FILE-AS:Cara the Tester"),
        "vcard: {}",
        loaded.vcard
    );
}
