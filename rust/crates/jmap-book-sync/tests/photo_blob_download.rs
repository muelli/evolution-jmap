// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A photo a server states as `blobId` (RFC 9610 section 2), not `uri`.
//!
//! EDS only shows a `PHOTO` line with inline bytes or a `uri` it already
//! understands. A `blobId`-only photo must become an inline `data:` URI for
//! EDS to show it at all, downloaded through the `Blob/get` download URL.

mod common;

use std::collections::BTreeMap;

use base64::Engine;
use common::Fixture;
use jmap_proto::contacts::{ContactCard, Media};

/// A card with one `photo` media entry naming `blob_id`, uploaded first.
fn seed_blob_photo(fixture: &Fixture, bytes: &[u8], media_type: &str) -> jmap_proto::Id {
    let uploaded = fixture
        .client()
        .upload_blob(&fixture.account_id, media_type, bytes)
        .unwrap();
    let mut card = ContactCard::simple(fixture.ours.clone(), "Vera Oldenburg", "vera@example.test");
    card.media = Some(BTreeMap::from([(
        "m".to_owned(),
        Media::from_blob_id(uploaded.blob_id)
            .with_kind("photo")
            .with_media_type(media_type),
    )]));
    fixture
        .client()
        .contact_create(&fixture.account_id, &card)
        .unwrap()
        .id
        .expect("server assigned id")
}

#[test]
fn a_blob_id_photo_is_downloaded_and_shown_inline() {
    let fixture = Fixture::start();
    let bytes = b"hello-photo-bytes".to_vec();
    let id = seed_blob_photo(&fixture, &bytes, "image/png");

    let info = fixture.sync().load_contact(id.as_str()).unwrap();

    let expected = base64::engine::general_purpose::STANDARD.encode(&bytes);
    assert!(
        info.vcard.contains(&expected),
        "expected the downloaded bytes inline in {:?}",
        info.vcard
    );
    assert!(info.vcard.contains("PHOTO"), "{:?}", info.vcard);
}

#[test]
fn a_blob_id_photo_with_an_upper_case_media_type_is_shown_inline() {
    // RFC 2045 section 5.1: type and subtype names are case-insensitive.
    for media_type in ["IMAGE/JPEG", "Image/Png"] {
        let fixture = Fixture::start();
        let bytes = b"hello-upper-case-photo".to_vec();
        let id = seed_blob_photo(&fixture, &bytes, media_type);

        let info = fixture.sync().load_contact(id.as_str()).unwrap();

        let expected = base64::engine::general_purpose::STANDARD.encode(&bytes);
        assert!(
            info.vcard.contains(&expected) && info.vcard.contains("PHOTO"),
            "expected the {media_type} photo inline in {:?}",
            info.vcard
        );
    }
}

#[test]
fn a_non_image_blob_id_photo_stays_hidden() {
    let fixture = Fixture::start();
    let id = seed_blob_photo(&fixture, b"not-a-picture", "application/octet-stream");

    let info = fixture.sync().load_contact(id.as_str()).unwrap();

    assert!(
        !info.vcard.contains("PHOTO"),
        "a non-image blob must not become a PHOTO line: {:?}",
        info.vcard
    );
}

#[test]
fn a_blob_id_photo_too_large_to_inline_stays_hidden() {
    let fixture = Fixture::start();
    // Over `MAX_INLINE_PHOTO_BYTES` (512 KiB).
    let bytes = vec![0x5a_u8; 600 * 1024];
    let id = seed_blob_photo(&fixture, &bytes, "image/png");

    let info = fixture.sync().load_contact(id.as_str()).unwrap();

    assert!(
        !info.vcard.contains("PHOTO"),
        "an oversized blob must not become a PHOTO line: {:?}",
        info.vcard
    );
}

#[test]
fn a_photo_well_under_the_byte_cap_is_still_inlined() {
    let fixture = Fixture::start();
    // Comfortably under `MAX_INLINE_PHOTO_BYTES` (512 KiB), but far bigger
    // than a few bytes, so a much smaller accidental cap would reject it.
    let bytes = vec![0x5a_u8; 100 * 1024];
    let id = seed_blob_photo(&fixture, &bytes, "image/png");

    let info = fixture.sync().load_contact(id.as_str()).unwrap();

    assert!(
        info.vcard.contains("PHOTO"),
        "a photo well under the cap must be inlined: {:?}",
        info.vcard
    );
}

#[test]
fn a_photo_that_already_has_a_uri_is_never_re_downloaded() {
    let fixture = Fixture::start();
    // A `photo` entry that already carries a `uri` must stay as it is, even if
    // it also names a `blob_id`: only an entry with no `uri` yet is resolved.
    let other = fixture
        .client()
        .upload_blob(&fixture.account_id, "image/png", b"replaced-bytes")
        .unwrap();
    let original = base64::engine::general_purpose::STANDARD.encode(b"original-bytes");
    let original_uri = format!("data:image/png;base64,{original}");
    let mut card = ContactCard::simple(fixture.ours.clone(), "Vera Oldenburg", "vera@example.test");
    card.media = Some(BTreeMap::from([(
        "m".to_owned(),
        Media::new(original_uri)
            .with_kind("photo")
            .with_blob_id(other.blob_id)
            .with_media_type("image/png"),
    )]));
    let id = fixture
        .client()
        .contact_create(&fixture.account_id, &card)
        .unwrap()
        .id
        .expect("server assigned id");

    let info = fixture.sync().load_contact(id.as_str()).unwrap();

    assert!(
        info.vcard.contains(&original),
        "a photo with its own uri already set must keep it: {:?}",
        info.vcard
    );
}

#[test]
fn a_blob_id_photo_nobody_touched_keeps_its_blob_id_on_save() {
    let fixture = Fixture::start();
    let bytes = b"hello-photo-bytes".to_vec();
    let id = seed_blob_photo(&fixture, &bytes, "image/png");

    let info = fixture.sync().load_contact(id.as_str()).unwrap();
    fixture
        .sync()
        .save_contact(&info.vcard, Some(id.as_str()))
        .unwrap();

    let media = fixture.card(&id).media.expect("media");
    assert_eq!(
        media.len(),
        1,
        "the unedited photo must not be duplicated under a new key: {media:?}"
    );
    assert!(
        media["m"].blob_id.is_some(),
        "an unedited blobId photo must keep its blobId, not be rewritten as a plain uri: {:?}",
        media["m"]
    );
}

#[test]
fn an_unchanged_blob_photo_with_an_alias_type_keeps_its_blob_id_when_editor_drops_type() {
    use jmap_book_sync::{Base, OnConflict};

    let cases: &[(&[u8], &str)] = &[
        (b"\xff\xd8\xff\xe0\0\x10JFIF\0", "image/jpeg"),
        (b"\xff\xd8\xff\xe0\0\x10JFIF\0", "image/jpg"),
        (b"\xff\xd8\xff\xe0\0\x10JFIF\0", "image/pjpeg"),
        (b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", "image/png"),
        (b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", "image/x-png"),
    ];

    for &(bytes, mime) in cases {
        let f = Fixture::start();
        let id = seed_blob_photo(&f, bytes, mime);
        let original = f.card(&id).media.unwrap();
        let base = f.sync().load_contact(id.as_str()).unwrap().vcard;
        let edited = base.replace("Vera", "Viola").replace(
            &format!("TYPE={}", &mime[6..]),
            "TYPE=\"X-EVOLUTION-UNKNOWN\"",
        );
        assert!(edited.contains("X-EVOLUTION-UNKNOWN"), "{base}");

        f.sync()
            .save_contact_since(
                Some(Base {
                    vcard: &base,
                    on_conflict: OnConflict::KeepLocal,
                }),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();
        assert_eq!(f.card(&id).media.unwrap(), original, "with base: {mime}");

        // Direct save without a base must also preserve the blob and type.
        let edited_again = edited.replace("Viola", "Valerie");
        f.sync()
            .save_contact(&edited_again, Some(id.as_str()))
            .unwrap();
        assert_eq!(f.card(&id).media.unwrap(), original, "without base: {mime}");
    }
}

#[test]
fn a_replaced_jpeg_photo_with_unknown_type_uploads_a_new_blob() {
    use jmap_book_sync::{Base, OnConflict};

    let f = Fixture::start();
    let old_bytes = b"\xff\xd8\xff\xe0\0\x10JFIF\0old";
    let new_bytes = b"\xff\xd8\xff\xe0\0\x10JFIF\0new";
    let id = seed_blob_photo(&f, old_bytes, "image/jpg");
    let original_blob_id = f.card(&id).media.unwrap()["m"].blob_id.clone().unwrap();
    let base = f.sync().load_contact(id.as_str()).unwrap().vcard;
    let old_b64 = base64::engine::general_purpose::STANDARD.encode(old_bytes);
    let new_b64 = base64::engine::general_purpose::STANDARD.encode(new_bytes);
    let edited = base
        .replace("TYPE=jpg", "TYPE=\"X-EVOLUTION-UNKNOWN\"")
        .replace(&old_b64, &new_b64);
    assert!(edited.contains(&new_b64), "{edited}");

    f.sync()
        .save_contact_since(
            Some(Base {
                vcard: &base,
                on_conflict: OnConflict::KeepLocal,
            }),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();

    let updated = f.card(&id).media.unwrap();
    let new_blob_id = updated["m"].blob_id.clone().expect("uploaded blobId");
    assert_ne!(new_blob_id, original_blob_id);
    assert_eq!(updated["m"].media_type.as_deref(), Some("image/jpeg"));
}

/// RFC 8620 section 6.1: the upload answer states the size of the blob. With a
/// different size the server does not have the whole picture, so it goes inline.
#[test]
fn a_replaced_photo_goes_inline_when_the_server_states_a_different_size() {
    let f = Fixture::start_with(
        jmap_mock::MockServer::builder().hostile(jmap_mock::HostileScenario::BlobSizeMismatch),
    );
    let old_bytes = b"\xff\xd8\xff\xe0\0\x10JFIF\0old";
    let new_bytes = b"\xff\xd8\xff\xe0\0\x10JFIF\0new";
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let mut card = ContactCard::simple(f.ours.clone(), "Vera Oldenburg", "vera@example.test");
    let mut photo = Media::default()
        .with_kind("photo")
        .with_media_type("image/jpeg");
    photo.uri = Some(format!("data:image/jpeg;base64,{}", encode(old_bytes)));
    card.media = Some(BTreeMap::from([("m".to_owned(), photo)]));
    let id = f.client().contact_create(&f.account_id, &card).unwrap().id;
    let id = id.expect("server assigned id");
    let shown = f.sync().load_contact(id.as_str()).unwrap().vcard;
    let edited = shown.replace(&encode(old_bytes), &encode(new_bytes));
    assert_ne!(edited, shown);

    f.sync().save_contact(&edited, Some(id.as_str())).unwrap();

    let stored = f.card(&id).media.unwrap();
    assert_eq!(stored["m"].blob_id, None);
    let uri = stored["m"].uri.as_deref().expect("the inline picture");
    assert!(uri.ends_with(&encode(new_bytes)), "{uri}");
}
