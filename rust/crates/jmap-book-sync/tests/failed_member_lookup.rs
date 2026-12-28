// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A member lookup of a listing that fails.
//!
//! EDS stores the cards of a listing that succeeds, and does not ask again for a
//! card that did not change. A listing that hides a member after a failure that
//! can go away hides it until the list changes, so such a listing must fail.

mod common;

use std::time::Duration;

use common::Fixture;
use jmap_book_sync::{Base, BookSync, OnConflict, SyncError};
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use jmap_vcard::GROUP_KIND;
use serde_json::{Value, json};

const MEMBER_UID: &str = "urn:test:member";

/// How the transport answers the member query.
#[derive(Clone, Copy)]
enum Answer {
    /// The connection fails.
    Offline,
    /// The user stops the operation.
    Stopped,
    /// The server answers with this HTTP status.
    Status(u16),
    /// The server answers each call with a method error of this type.
    MethodError(&'static str),
}

/// Answers each member query as `answer` says. Other requests go through.
struct FailMemberQuery {
    inner: UreqTransport,
    answer: Answer,
}

fn is_member_query(request: &HttpRequest<'_>) -> bool {
    request.body.is_some_and(|body| {
        let body = String::from_utf8_lossy(body);
        body.contains("ContactCard/query") && body.contains(MEMBER_UID)
    })
}

impl Transport for FailMemberQuery {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        if !is_member_query(&request) {
            return self.inner.execute(request);
        }
        let (status, content_type, body) = match self.answer {
            Answer::Stopped => return Err(TransportError::Cancelled),
            Answer::Offline => {
                return Err(TransportError::Failed(
                    "connection refused (test fault)".into(),
                ));
            }
            Answer::Status(status) => (
                status,
                "application/problem+json",
                json!({"type": "about:blank", "status": status}),
            ),
            Answer::MethodError(error_type) => {
                // The real answer gives the session state; each call becomes an error.
                let url = request.url.to_string();
                let real = self.inner.execute(request)?;
                let mut body: Value = serde_json::from_slice(&real.body).unwrap();
                for response in body["methodResponses"].as_array_mut().unwrap() {
                    let call_id = response[2].clone();
                    *response = json!(["error", {"type": error_type}, call_id]);
                }
                return Ok(HttpResponse {
                    final_url: url,
                    body: body.to_string().into_bytes(),
                    ..real
                });
            }
        };
        Ok(HttpResponse {
            status,
            content_type: Some(content_type.into()),
            body: body.to_string().into_bytes(),
            final_url: request.url.to_string(),
        })
    }
}

/// A group with one member card that has [`MEMBER_UID`].
fn group_with_a_member(fixture: &Fixture) -> Id {
    let client = fixture.client();
    let group = ContactCard::simple(fixture.ours.clone(), "Team", "team@example.test")
        .with_kind(GROUP_KIND);
    let group = client
        .contact_create(&fixture.account_id, &group)
        .unwrap()
        .id
        .unwrap();
    let mut member = ContactCard::simple(fixture.ours.clone(), "Ada Adams", "ada@example.test");
    member.uid = Some(MEMBER_UID.to_owned());
    client.contact_create(&fixture.account_id, &member).unwrap();
    client
        .contact_update(
            &fixture.account_id,
            &group,
            json!({"members": {MEMBER_UID: true}}),
        )
        .unwrap();
    group
}

/// The book, with a client whose member query gets `answer`.
fn sync_with(fixture: &Fixture, answer: Answer) -> BookSync {
    let client = Client::builder()
        .transport(FailMemberQuery {
            inner: UreqTransport::new(Duration::from_secs(10)),
            answer,
        })
        .max_rate_limit_retries(1)
        .connect(fixture.server.origin(), Credentials::none())
        .expect("a client");
    BookSync::new(client, fixture.account_id.clone(), fixture.ours.clone())
}

/// Lists the book with a client whose member query gets `answer`.
fn list_with(fixture: &Fixture, answer: Answer) -> Result<Vec<String>, SyncError> {
    let (_state, contacts) = sync_with(fixture, answer).list_existing()?;
    Ok(contacts.into_iter().map(|info| info.vcard).collect())
}

fn assert_fails(answer: Answer, what: &str) {
    let fixture = Fixture::start();
    group_with_a_member(&fixture);

    let listed = list_with(&fixture, answer);

    assert!(
        listed.is_err(),
        "a listing with {what} in the member query hid the member: {listed:?}"
    );
}

#[test]
fn a_listing_with_no_connection_for_a_member_lookup_fails() {
    assert_fails(Answer::Offline, "no connection");
}

#[test]
fn a_listing_with_a_server_fault_in_a_member_lookup_fails() {
    assert_fails(Answer::Status(503), "HTTP 503");
}

#[test]
fn a_listing_with_a_failed_method_in_a_member_lookup_fails() {
    assert_fails(Answer::MethodError("serverFail"), "serverFail");
    assert_fails(
        Answer::MethodError("serverUnavailable"),
        "serverUnavailable",
    );
}

/// A server that refuses the `uid` filter refuses it each time: the listing
/// shows the group without the member, so that the other cards still arrive.
#[test]
fn a_listing_whose_member_lookup_the_server_refuses_shows_the_group() {
    let fixture = Fixture::start();
    group_with_a_member(&fixture);

    let listed = list_with(&fixture, Answer::MethodError("unsupportedFilter")).unwrap();

    let group = listed
        .iter()
        .find(|vcard| vcard.contains("FN:Team"))
        .expect("the group is listed");
    assert!(
        !group.contains("X-EVOLUTION-DEST-CONTACT-UID"),
        "the group names a member with no known id: {group}"
    );
    assert!(listed.iter().any(|vcard| vcard.contains("FN:Ada Adams")));
}

/// Adds the card `added` to the group. The vCard does not show the member with
/// [`MEMBER_UID`], because the lookup of that member gave no card before.
fn add_to_the_group(
    fixture: &Fixture,
    group: &Id,
    added: &Id,
    answer: Answer,
) -> Result<(), SyncError> {
    let refused = Answer::MethodError("unsupportedFilter");
    let shown = sync_with(fixture, refused).load_contact(group.as_str())?;
    let line = format!("EMAIL;X-EVOLUTION-DEST-CONTACT-UID={added}:Eva <eva@example.test>");
    let edited = shown
        .vcard
        .replace("END:VCARD", &format!("{line}\r\nEND:VCARD"));
    let base = Base {
        vcard: &shown.vcard,
        on_conflict: OnConflict::KeepLocal,
    };
    sync_with(fixture, answer)
        .save_contact_since(Some(base), &edited, Some(group.as_str()))
        .map(drop)
}

#[test]
fn a_save_keeps_a_member_whose_lookup_the_server_refuses() {
    let fixture = Fixture::start();
    let group = group_with_a_member(&fixture);
    let added = fixture.seed(&fixture.ours, "Eva Ernst", "eva@example.test");
    let added_uid = fixture.card(&added).uid.unwrap();

    let refused = Answer::MethodError("unsupportedFilter");
    add_to_the_group(&fixture, &group, &added, refused).unwrap();

    let members = fixture.card(&group).members.unwrap();
    let expected = [(MEMBER_UID.to_owned(), true), (added_uid, true)];
    assert_eq!(members, expected.into());
}

#[test]
fn a_save_stopped_during_a_member_lookup_writes_nothing() {
    let fixture = Fixture::start();
    let group = group_with_a_member(&fixture);
    let added = fixture.seed(&fixture.ours, "Eva Ernst", "eva@example.test");

    let saved = add_to_the_group(&fixture, &group, &added, Answer::Stopped);

    let stopped = matches!(saved, Err(SyncError::Client(jmap_client::Error::Cancelled)));
    assert!(stopped, "{saved:?}");
    let members = fixture.card(&group).members.unwrap();
    assert_eq!(members, [(MEMBER_UID.to_owned(), true)].into());
}
