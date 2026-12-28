// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A photo that does not download during a refresh. The contact arrives
//! without it, and the next refresh asks for the contact again.
//!
//! `jmap-cal-sync` has the same cases for a file in `tests/attachment_retry.rs`.

mod common;

use std::collections::BTreeMap;

use common::Fixture;
use common::blob_faults::{BlobFault, blob_client};
use jmap_book_sync::{Base, BookSync, ContactInfo, OnConflict, SyncError};
use jmap_proto::Id;
use jmap_proto::contacts::{ContactCard, Media};
use serde_json::json;

/// A contact with one photo, a sync whose downloads fail as the fault tells, and the fault.
fn contact_with_photo(fixture: &Fixture) -> (Id, BookSync, BlobFault) {
    let client = fixture.client();
    let photo = client
        .upload_blob(&fixture.account_id, "image/png", b"photo-bytes")
        .unwrap();
    let mut card = ContactCard::simple(fixture.ours.clone(), "Vera Oldenburg", "vera@example.test");
    card.media = Some(BTreeMap::from([(
        "m".to_owned(),
        Media::from_blob_id(photo.blob_id)
            .with_kind("photo")
            .with_media_type("image/png"),
    )]));
    let id = client
        .contact_create(&fixture.account_id, &card)
        .unwrap()
        .id
        .unwrap();
    let fault = BlobFault::default();
    let sync = fixture.sync_with(blob_client(fixture.server.origin(), &fault));
    (id, sync, fault)
}

fn has_photo(info: &ContactInfo) -> bool {
    info.vcard.contains("PHOTO")
}

#[test]
fn a_photo_that_fails_in_the_first_sync_arrives_with_the_next_refresh() {
    for status in [None, Some(503)] {
        let fixture = Fixture::start();
        let (id, sync, fault) = contact_with_photo(&fixture);
        fault.set(status);
        let (tag, contacts) = sync.list_existing().unwrap();
        assert_eq!(contacts.len(), 1, "the contact itself arrives");
        assert!(!has_photo(&contacts[0]));

        fault.clear();
        let changes = sync.get_changes(&tag).unwrap();

        assert_eq!(changes.changed.len(), 1, "{status:?}");
        assert_eq!(changes.changed[0].uid, id.as_str());
        assert!(has_photo(&changes.changed[0]));
        let quiet = sync.get_changes(&changes.new_state).unwrap();
        assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
    }
}

#[test]
fn a_photo_that_fails_in_a_delta_arrives_with_a_later_refresh() {
    let fixture = Fixture::start();
    let (id, sync, fault) = contact_with_photo(&fixture);
    let (tag, _) = sync.list_existing().unwrap();
    fixture
        .client()
        .contact_update(&fixture.account_id, &id, json!({"name/full": "Vera O."}))
        .unwrap();
    fault.set(None);

    let first = sync.get_changes(&tag).unwrap();

    assert!(!has_photo(&first.changed[0]));
    fault.clear();
    let second = sync.get_changes(&first.new_state).unwrap();
    assert!(has_photo(&second.changed[0]));
}

#[test]
fn a_photo_that_the_server_refuses_for_good_is_not_asked_again() {
    let fixture = Fixture::start();
    let (_, sync, fault) = contact_with_photo(&fixture);
    fault.set(Some(404));

    let (tag, _) = sync.list_existing().unwrap();

    let changes = sync.get_changes(&tag).unwrap();
    assert!(changes.changed.is_empty());
    assert_eq!(changes.new_state, tag);
}

/// Saves the contact with the given name, with or without its photo.
fn save(
    sync: &BookSync,
    id: &Id,
    base: &ContactInfo,
    name: &str,
    keep_photo: bool,
) -> Result<ContactInfo, SyncError> {
    let edited: Vec<String> = base
        .vcard
        .replace("\r\n ", "")
        .split("\r\n")
        .filter(|line| keep_photo || !line.starts_with("PHOTO"))
        .map(|line| line.replace("FN:Vera Oldenburg", &format!("FN:{name}")))
        .collect();
    let base = Base {
        vcard: &base.vcard,
        on_conflict: OnConflict::KeepLocal,
    };
    sync.save_contact_since(Some(base), &edited.join("\r\n"), Some(id.as_str()))
}

#[test]
fn the_removal_of_a_photo_that_does_not_download_is_not_reported_as_done() {
    let fixture = Fixture::start();
    let (id, sync, fault) = contact_with_photo(&fixture);
    let base = sync.load_contact(id.as_str()).unwrap();
    fault.set(Some(503));

    let refused = save(&sync, &id, &base, "Vera Oldenburg", false);

    assert!(
        matches!(
            refused,
            Err(SyncError::Client(jmap_client::Error::Http {
                status: 503,
                ..
            }))
        ),
        "{refused:?}"
    );
    fault.clear();
    save(&sync, &id, &base, "Vera Oldenburg", false).unwrap();
    let media = fixture.card(&id).media.unwrap_or_default();
    assert!(media.is_empty(), "{media:?}");
}

#[test]
fn an_edit_of_the_name_does_not_wait_for_a_photo_that_does_not_download() {
    let fixture = Fixture::start();
    let (id, sync, fault) = contact_with_photo(&fixture);
    let base = sync.load_contact(id.as_str()).unwrap();
    fault.set(Some(503));

    save(&sync, &id, &base, "Vera O.", true).unwrap();

    let card = fixture.card(&id);
    assert_eq!(
        card.name.and_then(|name| name.full).as_deref(),
        Some("Vera O.")
    );
    assert_eq!(card.media.map(|media| media.len()), Some(1));
}
