// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Each `BookSync` operation keeps the client error of a failed call, so that
//! the backend can tell an expired sign-in, a busy server, an outage and a
//! cancel apart. A failed write changes nothing on the server.
//!
//! `jmap-cal-sync` has the same cases in `tests/failures.rs`.

mod common;

use common::Fixture;
use common::faults::{Fault, Switch, faulty_client};
use jmap_book_sync::{BookSync, SyncError};
use jmap_proto::{Id, State};

const NEW_CONTACT: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:pas-id-68A2F1C400000001\r\n\
FN:Ines Halvorsen\r\n\
N:Halvorsen;Ines;;;\r\n\
EMAIL;TYPE=WORK:ines@example.com\r\n\
END:VCARD\r\n";

/// A card on the server, the state before any operation, and a sync whose
/// calls fail as the returned switch selects.
fn faulty(
    fixture: &Fixture,
) -> (
    Id,
    State,
    BookSync,
    Switch,
    jmap_client::transport::CancelFlag,
) {
    let id = fixture.seed(&fixture.ours, "Odile Brandt", "odile@example.com");
    let (state, _) = fixture.sync().list_existing().unwrap();
    let switch = Switch::default();
    let (client, cancel) = faulty_client(fixture.server.origin(), &switch);
    (id, state, fixture.sync_with(client), switch, cancel)
}

/// Each public operation once, with its name.
fn every_operation(
    fixture: &Fixture,
    sync: &BookSync,
    id: &Id,
    since: &State,
) -> Vec<(&'static str, Result<(), SyncError>)> {
    let edited = fixture
        .sync()
        .load_contact(id.as_ref())
        .unwrap()
        .vcard
        .replace("FN:Odile Brandt", "FN:Odile Brandt-Sauer");
    vec![
        ("list", sync.list_existing().map(drop)),
        ("load", sync.load_contact(id.as_ref()).map(drop)),
        ("create", sync.save_contact(NEW_CONTACT, None).map(drop)),
        (
            "edit",
            sync.save_contact(&edited, Some(id.as_ref())).map(drop),
        ),
        ("remove", sync.remove_contact(id.as_ref())),
        ("changes", sync.get_changes(since).map(drop)),
    ]
}

/// The error of each operation; a panic names an operation that did not fail
/// with a client error.
fn client_errors(
    results: Vec<(&'static str, Result<(), SyncError>)>,
) -> Vec<(&'static str, SyncError)> {
    results
        .into_iter()
        .map(|(name, result)| match result {
            Err(error @ SyncError::Client(_)) => (name, error),
            other => panic!("{name}: expected a client error, got {other:?}"),
        })
        .collect()
}

/// The client error in `error`, which `client_errors` checked.
fn client(error: &SyncError) -> &jmap_client::Error {
    match error {
        SyncError::Client(client) => client,
        other => unreachable!("checked by client_errors: {other:?}"),
    }
}

/// The server holds exactly what it held at `state`.
fn assert_unchanged(fixture: &Fixture, state: &State, id: &Id) {
    let (now, cards) = fixture.sync().list_existing().unwrap();
    assert_eq!(&now, state, "a failed operation changed the server");
    assert_eq!(
        cards.len(),
        1,
        "a failed create or remove reached the server"
    );
    let vcard = fixture.sync().load_contact(id.as_ref()).unwrap().vcard;
    assert!(
        vcard.contains("FN:Odile Brandt\r\n"),
        "a failed edit reached the server: {vcard}"
    );
}

#[test]
fn an_expired_sign_in_fails_each_operation_as_unauthorized() {
    let fixture = Fixture::start();
    let (id, state, sync, switch, _) = faulty(&fixture);

    switch.set(Fault::Status(401));
    let results = every_operation(&fixture, &sync, &id, &state);
    switch.clear();

    for (name, error) in client_errors(results) {
        assert!(error.is_unauthorized(), "{name}: not unauthorized: {error}");
        assert!(!error.is_cannot_calculate_changes(), "{name}: {error}");
    }
    assert_unchanged(&fixture, &state, &id);
}

#[test]
fn a_busy_server_fails_each_operation_as_rate_limited() {
    let fixture = Fixture::start();
    let (id, state, sync, switch, _) = faulty(&fixture);

    switch.set(Fault::Status(429));
    let results = every_operation(&fixture, &sync, &id, &state);
    switch.clear();

    for (name, error) in client_errors(results) {
        assert!(
            client(&error).is_rate_limited(),
            "{name}: not rate limited: {error}"
        );
        assert!(!error.is_unauthorized(), "{name}: {error}");
    }
    assert_unchanged(&fixture, &state, &id);
}

#[test]
fn a_server_fault_fails_each_operation_with_its_status() {
    let fixture = Fixture::start();
    let (id, state, sync, switch, _) = faulty(&fixture);

    switch.set(Fault::Status(500));
    let results = every_operation(&fixture, &sync, &id, &state);
    switch.clear();

    for (name, error) in client_errors(results) {
        assert!(
            matches!(client(&error), jmap_client::Error::Http { status: 500, .. }),
            "{name}: expected HTTP 500, got {error:?}"
        );
        assert!(!error.is_unauthorized() && !error.is_cannot_calculate_changes());
    }
    assert_unchanged(&fixture, &state, &id);
}

#[test]
fn an_unreachable_server_fails_each_operation_as_a_transport_error() {
    let fixture = Fixture::start();
    let (id, state, sync, switch, _) = faulty(&fixture);

    switch.set(Fault::Offline);
    let results = every_operation(&fixture, &sync, &id, &state);
    switch.clear();

    for (name, error) in client_errors(results) {
        assert!(
            matches!(client(&error), jmap_client::Error::Transport(_)),
            "{name}: expected a transport error, got {error:?}"
        );
        assert!(!error.is_unauthorized() && !error.is_cannot_calculate_changes());
    }
    assert_unchanged(&fixture, &state, &id);
}

#[test]
fn the_same_sync_works_again_when_the_server_is_back() {
    let fixture = Fixture::start();
    let (id, state, sync, switch, _) = faulty(&fixture);

    switch.set(Fault::Offline);
    assert!(sync.list_existing().is_err());
    switch.clear();

    let (now, cards) = sync.list_existing().unwrap();
    assert_eq!(now, state);
    assert_eq!(cards.len(), 1);
    sync.load_contact(id.as_ref()).unwrap();
}

#[test]
fn a_cancelled_sync_fails_each_operation_as_cancelled() {
    let fixture = Fixture::start();
    let (id, state, sync, _, cancel) = faulty(&fixture);

    cancel.cancel();
    let results = every_operation(&fixture, &sync, &id, &state);

    for (name, error) in client_errors(results) {
        assert!(
            matches!(client(&error), jmap_client::Error::Cancelled),
            "{name}: expected a cancel, got {error:?}"
        );
    }
    assert_unchanged(&fixture, &state, &id);
}

#[test]
fn a_cancel_after_the_first_call_of_an_edit_writes_nothing() {
    let fixture = Fixture::start();
    let (id, state, sync, switch, _) = faulty(&fixture);
    let edited = fixture
        .sync()
        .load_contact(id.as_ref())
        .unwrap()
        .vcard
        .replace("FN:Odile Brandt", "FN:Odile Brandt-Sauer");

    switch.set(Fault::CancelAfterFirstCall);
    let result = sync.save_contact(&edited, Some(id.as_ref()));

    assert!(
        matches!(
            result,
            Err(SyncError::Client(jmap_client::Error::Cancelled))
        ),
        "expected a cancel, got {result:?}"
    );
    assert_unchanged(&fixture, &state, &id);
}

#[test]
fn a_state_the_server_does_not_know_asks_for_a_full_listing() {
    for builder in [
        jmap_mock::MockServer::builder(),
        jmap_mock::MockServer::builder().stalwart_shaped_unrecognized_changes_state(),
    ] {
        let fixture = Fixture::start_with(builder);
        let error = fixture
            .sync()
            .get_changes(&State::from("no-such-state"))
            .unwrap_err();

        assert!(error.is_cannot_calculate_changes(), "got {error}");
        assert!(!error.is_unauthorized(), "got {error}");
    }
}
