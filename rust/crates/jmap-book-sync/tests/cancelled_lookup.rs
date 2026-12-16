// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A stop during the photo download or the member lookup of a listing.
//!
//! EDS stores the cards of a listing that succeeds, so a stopped listing must fail.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::Fixture;
use jmap_book_sync::{BookSync, SyncError};
use jmap_client::transport::{
    CancelScope, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{CancelFlag, Client, Credentials};
use jmap_proto::contacts::{ContactCard, Media};
use jmap_vcard::GROUP_KIND;
use serde_json::json;

/// Sets `flag` and reports a cancel for the first request that `is_the_one` names.
struct StopAt {
    inner: UreqTransport,
    flag: CancelFlag,
    is_the_one: fn(&HttpRequest<'_>) -> bool,
}

impl Transport for StopAt {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        if self.flag.is_cancelled() || (self.is_the_one)(&request) {
            self.flag.cancel();
            return Err(TransportError::Cancelled);
        }
        self.inner.execute(request)
    }
}

/// Lists the book with a client that stops at `is_the_one`.
fn list_stopped_at(
    fixture: &Fixture,
    is_the_one: fn(&HttpRequest<'_>) -> bool,
) -> Result<Vec<String>, SyncError> {
    let flag = CancelFlag::new();
    let client = Client::builder()
        .transport(StopAt {
            inner: UreqTransport::new(Duration::from_secs(10)),
            flag: flag.clone(),
            is_the_one,
        })
        .connect(fixture.server.origin(), Credentials::none())
        .expect("a client");
    let sync = BookSync::new(client, fixture.account_id.clone(), fixture.ours.clone());
    let _scope = CancelScope::install(&flag);
    let (_state, contacts) = sync.list_existing()?;
    Ok(contacts.into_iter().map(|info| info.vcard).collect())
}

fn is_cancelled(result: &Result<Vec<String>, SyncError>) -> bool {
    matches!(
        result,
        Err(SyncError::Client(jmap_client::Error::Cancelled))
    )
}

#[test]
fn a_listing_stopped_during_a_photo_download_fails() {
    let fixture = Fixture::start();
    let blob = fixture
        .client()
        .upload_blob(&fixture.account_id, "image/png", b"photo-bytes".to_vec())
        .unwrap();
    let mut card = ContactCard::simple(fixture.ours.clone(), "Vera Oldenburg", "vera@example.test");
    card.media = Some(BTreeMap::from([(
        "m".to_owned(),
        Media::from_blob_id(blob.blob_id)
            .with_kind("photo")
            .with_media_type("image/png"),
    )]));
    fixture
        .client()
        .contact_create(&fixture.account_id, &card)
        .unwrap();

    let listed = list_stopped_at(&fixture, |request| request.url.contains("/download/"));

    assert!(
        is_cancelled(&listed),
        "the stopped listing gave a card with no photo: {listed:?}"
    );
}

#[test]
fn a_listing_stopped_during_a_member_lookup_fails() {
    let fixture = Fixture::start();
    let client = fixture.client();
    let group = ContactCard::simple(fixture.ours.clone(), "Team", "team@example.test")
        .with_kind(GROUP_KIND);
    let group = client
        .contact_create(&fixture.account_id, &group)
        .unwrap()
        .id
        .unwrap();
    let mut member = ContactCard::simple(fixture.ours.clone(), "Ada Adams", "ada@example.test");
    member.uid = Some("urn:test:member".to_owned());
    client.contact_create(&fixture.account_id, &member).unwrap();
    client
        .contact_update(
            &fixture.account_id,
            &group,
            json!({"members": {"urn:test:member": true}}),
        )
        .unwrap();

    let listed = list_stopped_at(&fixture, |request| {
        request.body.is_some_and(|body| {
            let body = String::from_utf8_lossy(body);
            body.contains("ContactCard/query") && body.contains("urn:test:member")
        })
    });

    assert!(
        is_cancelled(&listed),
        "the stopped listing gave a group with no member: {listed:?}"
    );
}
