// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact whose photo or logo is a local file.
//!
//! The meta backend reads a `file:` photo into the card before the save. If it
//! cannot read the file, it refuses the whole contact. Old phone exports have
//! such photos with a path that no longer exists.

use jmap_mock::MockServer;

mod common;
use common::live::{LiveBookBackend, TempDir};

fn backend() -> (MockServer, LiveBookBackend) {
    let server = MockServer::builder().start();
    let book_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_address_book("Personal", true)
    });
    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    (server, backend)
}

fn card(uid: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Nora Nine\r\n\
         EMAIL:nora@example.com\r\n{extra}END:VCARD\r\n"
    )
}

const MISSING_PHOTO: &str =
    "PHOTO;VALUE=uri:file:///home/user/.osso-abook/photos/no-such-file.jpg\r\n";
const MISSING_LOGO: &str = "LOGO;VALUE=URI:file:///nonexistent/logo%20one.png\r\n";

#[test]
fn a_contact_with_a_missing_local_photo_is_saved_without_it() {
    let (server, backend) = backend();

    let (uid, _) = backend
        .create_contact(&card("pas-id-n900", MISSING_PHOTO))
        .expect("the contact is saved without the photo");

    let cached = backend.cached_contact_vcard(&uid);
    assert!(cached.contains("FN:Nora Nine"), "{cached}");
    assert!(!cached.contains("PHOTO"), "{cached}");
    assert_eq!(server_cards(&server), 1);
}

#[test]
fn a_contact_with_a_missing_local_logo_is_saved_without_it() {
    let (server, backend) = backend();

    let (uid, _) = backend
        .create_contact(&card("pas-id-logo", MISSING_LOGO))
        .expect("the contact is saved without the logo");

    let cached = backend.cached_contact_vcard(&uid);
    assert!(!cached.contains("LOGO"), "{cached}");
    assert_eq!(server_cards(&server), 1);
}

#[test]
fn an_edit_that_adds_a_missing_local_photo_is_saved_without_it() {
    let (_server, backend) = backend();
    let (uid, _) = backend
        .create_contact(&card("pas-id-edit", ""))
        .expect("created");

    let edited = backend.cached_contact_vcard(&uid).replace(
        "END:VCARD",
        &format!("NOTE:edited\r\n{MISSING_PHOTO}END:VCARD"),
    );
    let note = backend
        .modify_contact(&edited)
        .expect("the edit is saved without the photo");

    assert_eq!(note.as_deref(), Some("edited"));
    let cached = backend.cached_contact_vcard(&uid);
    assert!(cached.contains(":edited\r\n"), "{cached}");
    assert!(!cached.contains("PHOTO"), "{cached}");
}

#[test]
fn a_missing_photo_file_of_the_cache_still_fails_the_save() {
    let (server, backend) = backend();
    let photo = format!(
        "PHOTO;VALUE=uri:file://{}\r\n",
        backend.cache_dir().join("PHOTO-gone-0.png").display()
    );

    let refused = backend.create_contact(&card("pas-id-cache", &photo));

    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(server_cards(&server), 0);
}

#[test]
fn a_readable_local_photo_is_still_sent() {
    let (server, backend) = backend();
    let dir = TempDir::new("book-local-photo");
    let path = dir.path().join("face.png");
    std::fs::write(&path, PNG).expect("photo written");
    let photo = format!("PHOTO;VALUE=uri:file://{}\r\n", path.display());

    let (uid, _) = backend
        .create_contact(&card("pas-id-readable", &photo))
        .expect("created");

    let cached = backend.cached_contact_vcard(&uid);
    assert!(cached.contains("PHOTO"), "{cached}");
    assert!(!cached.contains("face.png"), "{cached}");
    let photos = server.with_account_mut(server.account_id(), |account| {
        account
            .contact_cards
            .iter()
            .map(|(_, card)| card.media.as_ref().map_or(0, |media| media.len()))
            .sum::<usize>()
    });
    assert_eq!(photos, 1);
}

fn server_cards(server: &MockServer) -> usize {
    server.with_account_mut(server.account_id(), |account| account.contact_cards.len())
}

/// A 1x1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];
