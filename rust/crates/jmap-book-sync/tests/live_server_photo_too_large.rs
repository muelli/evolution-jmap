// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests a contact photo that is too large for a real server.
//!
//! Real Stalwart (0.16) refuses a card larger than 512 KiB and does not
//! advertise that limit. The contacts capability of RFC 9610 has no field for
//! it. Stalwart refuses with `invalidProperties` and gives the reason only in
//! the description, not with the `tooLarge` of RFC 8620.
//! `tests/photo_too_large.rs` proves the mapping against the `tooLarge` of
//! `jmap-mockd`. This test proves that the code also recognises the wording of
//! the real server. Thus the user sees a request to choose a smaller picture,
//! not a protocol error.
//!
//! RFC 9610 sets no card size limit, so a server is free to accept a 1 MB
//! photo. Cyrus does (confirmed up to 20 MB with an inline `media` `uri`).
//! When the server accepts the card, this test skips instead of failing: it
//! can only prove the `PhotoTooLarge` mapping against a server that enforces
//! some limit.
//!
//! ## Running it
//!
//! Use the same environment as `live_server.rs` (see
//! `docs/manual-test-live-server.md`).
//!
//! ```console
//! $ cargo test -p evolution-jmap-book-sync -- --ignored
//! ```
//!
//! A test skips (it does not fail) when `JMAP_LIVE_SERVER_WRITE_USER` is unset.

use base64::Engine;
use jmap_book_sync::{BookSync, SyncError};
use jmap_proto::session::CAPABILITY_CONTACTS;
use jmap_test_support::connect_for_write;

/// Saves a new contact with a 1 MB photo. This is twice the Stalwart limit and
/// much less than its 10 MB `maxSizeRequest`, so the refusal comes from the
/// card limit.
#[test]
#[ignore = "needs a real JMAP server; see live_server.rs"]
fn a_photo_the_real_server_refuses_is_reported_as_too_large() {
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

    let photo = base64::engine::general_purpose::STANDARD.encode(vec![0x5a_u8; 1_000_000]);
    let vcard = format!(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         UID:pas-id-not-a-server-id\r\n\
         FN:agent-bsphotosize\r\n\
         PHOTO;ENCODING=b;TYPE=JPEG:{photo}\r\n\
         END:VCARD\r\n"
    );

    match sync.save_contact(&vcard, None) {
        Err(SyncError::PhotoTooLarge { photo_octets }) => assert_eq!(photo_octets, 1_000_000),
        Err(other) => panic!("expected PhotoTooLarge, got {other:?}"),
        Ok(saved) => {
            sync.remove_contact(&saved.uid).ok();
            eprintln!(
                "the server stored a 1 MB photo; it enforces no card size limit this small, \
                 skipping (cannot prove the PhotoTooLarge mapping here)"
            );
        }
    }
}
