// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify the mock server's one-shot method hold knob.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::State;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::contacts::ContactCard;
use serde_json::json;

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn hold_next_method_pauses_contact_changes_until_released_and_sees_concurrent_edit() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let card_id = server.with_account_mut(account_id.clone(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id, "Alice v1", "alice@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        id
    });

    let origin = server.origin().to_owned();
    let client = Client::connect(&origin, Credentials::none()).expect("connect");
    let initial = client
        .contact_get(&account_id, std::slice::from_ref(&card_id))
        .expect("initial get");
    let since = initial.state.clone();

    let hold = server.hold_next_method("ContactCard/changes");
    assert!(!hold.is_held(), "nothing has arrived yet");

    let (done_tx, done_rx) = mpsc::channel();
    let reader_origin = origin.clone();
    let reader_account = account_id.clone();
    let reader_since = since.clone();
    let reader = thread::spawn(move || {
        let reader_client = Client::connect(&reader_origin, Credentials::none()).expect("connect");
        let response = reader_client
            .all_changes(&reader_account, "ContactCard", &reader_since)
            .expect("contact changes");
        done_tx.send(response).expect("send changes response");
    });

    hold.wait_until_held(WAIT);
    assert!(hold.is_held(), "ContactCard/changes should be held");

    // While ContactCard/changes is held, another client can still update the card.
    client
        .contact_update(
            &account_id,
            &card_id,
            json!({"notes": {"n1": {"note": "edited while held"}}}),
        )
        .expect("concurrent update succeeds while changes is held");

    assert!(
        done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "held ContactCard/changes must not complete before release"
    );

    hold.release();

    let changes = done_rx
        .recv_timeout(WAIT)
        .expect("released ContactCard/changes completes");
    reader.join().expect("reader thread exits cleanly");

    assert!(
        changes.updated.contains(&card_id),
        "before-dispatch hold should observe edits made while held: {changes:?}"
    );
    assert_ne!(changes.new_state, since);

    // One-shot: a subsequent ContactCard/changes call returns immediately.
    let second = client
        .all_changes(&account_id, "ContactCard", &changes.new_state)
        .expect("second contact changes is not held");
    assert!(second.updated.is_empty());
}

#[test]
fn hold_next_method_pauses_calendar_event_changes_until_released() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let event_id = server.with_account_mut(account_id.clone(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(cal_id, "Standup v1", "2026-01-15T13:00:00", "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        id
    });

    let origin = server.origin().to_owned();
    let client = Client::connect(&origin, Credentials::none()).expect("connect");
    let initial = client
        .event_get(&account_id, std::slice::from_ref(&event_id))
        .expect("initial event get");
    let since: State = initial.state.clone();

    let hold = server.hold_next_method("CalendarEvent/changes");

    let (done_tx, done_rx) = mpsc::channel();
    let reader_origin = origin.clone();
    let reader_account = account_id.clone();
    let reader_since = since.clone();
    let reader = thread::spawn(move || {
        let reader_client = Client::connect(&reader_origin, Credentials::none()).expect("connect");
        let response = reader_client
            .event_changes(&reader_account, &reader_since)
            .expect("event changes");
        done_tx.send(response).expect("send event changes");
    });

    hold.wait_until_held(WAIT);

    client
        .event_update(
            &account_id,
            &event_id,
            json!({"description": "updated while held"}),
        )
        .expect("concurrent event update succeeds");

    hold.release();

    let changes = done_rx
        .recv_timeout(WAIT)
        .expect("released CalendarEvent/changes completes");
    reader.join().expect("reader thread exits cleanly");

    assert!(
        changes.updated.contains(&event_id),
        "before-dispatch hold should observe event edits made while held: {changes:?}"
    );
}

#[test]
fn before_response_hold_snapshots_state_before_waiting() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let card_id = server.with_account_mut(account_id.clone(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id, "Alice v1", "alice@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        id
    });

    let origin = server.origin().to_owned();
    let client = Client::connect(&origin, Credentials::none()).expect("connect");
    let hold = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);

    let (done_tx, done_rx) = mpsc::channel();
    let reader_origin = origin.clone();
    let reader_account = account_id.clone();
    let reader_card = card_id.clone();
    let reader = thread::spawn(move || {
        let reader_client = Client::connect(&reader_origin, Credentials::none()).expect("connect");
        let response = reader_client
            .contact_get(&reader_account, std::slice::from_ref(&reader_card))
            .expect("contact get");
        done_tx.send(response).expect("send get response");
    });

    hold.wait_until_held(WAIT);

    // Mutate after the server already computed the response for the held get.
    client
        .contact_update(
            &account_id,
            &card_id,
            json!({"notes": {"n1": {"note": "later version"}}}),
        )
        .expect("concurrent update succeeds");

    hold.release();

    let fetched = done_rx
        .recv_timeout(WAIT)
        .expect("released ContactCard/get completes");
    reader.join().expect("reader thread exits cleanly");

    let card = fetched.list.first().expect("card returned");
    assert!(
        card.notes.as_ref().is_none_or(|n| n.is_empty()),
        "before-response hold should return the snapshot captured before the later edit: {card:?}"
    );
}

#[test]
fn dropping_a_hold_releases_the_waiting_request() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let origin = server.origin().to_owned();

    let hold = server.hold_next_method("ContactCard/changes");
    let (done_tx, done_rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let reader_client = Client::connect(&origin, Credentials::none()).expect("connect");
        let response = reader_client
            .all_changes(&account_id, "ContactCard", &State::new("0"))
            .expect("contact changes completes after drop");
        let _ = done_tx.send(response);
    });

    hold.wait_until_held(WAIT);
    drop(hold);

    let response = done_rx
        .recv_timeout(WAIT)
        .expect("reader completes after hold drop");
    reader.join().expect("reader thread exits cleanly");
    assert_eq!(response.new_state, State::new("1"));
}
