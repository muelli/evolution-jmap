// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the per-resource fan-out decision in
//! `resources::resources`: kept, hidden (`isSubscribed: false`) or dropped
//! (no id). Debugging a hidden address book needed this decision in the log
//! (see item 266(a)), and the function logged nothing.

use jmap_client::{Client, Credentials};
use jmap_collection_sync::{Fanout, Parts};
use jmap_mock::{AccountState, DEFAULT_ACCOUNT_ID, MockServer, ServerState};
use jmap_proto::Id;
use jmap_tracing_capture::capture;
use std::sync::{Arc, Mutex};
use tracing::Level;

type Captured = Vec<(Level, String, String)>;

fn field<'a>(captured: &'a Captured, name: &str) -> Vec<&'a str> {
    captured
        .iter()
        .filter(|(_, n, _)| n == name)
        .map(|(_, _, v)| v.as_str())
        .collect()
}

fn with_account(state: &Arc<Mutex<ServerState>>, f: impl FnOnce(&mut AccountState)) {
    let mut state = state.lock().expect("the mock server thread is alive");
    let id = Id::new(DEFAULT_ACCOUNT_ID);
    f(state.account_mut(&id).expect("the default account"));
}

#[test]
fn a_kept_address_book_is_traced_with_its_id_and_name() {
    let server = MockServer::builder().start();
    let state = server.state();
    with_account(&state, |account| {
        account.seed_address_book("Personal", true);
    });
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");

    let (fanout, captured) = capture(|| Fanout::discover(&client, Parts::ALL));
    let fanout = fanout.expect("the mock answers every listing it is asked for");

    let kept_id = fanout.address_books[0].id.as_str().to_owned();
    let names = field(&captured, "name");
    assert!(
        names.contains(&"Personal"),
        "expected a trace of the kept collection's name, got {captured:?}"
    );
    let ids = field(&captured, "id");
    assert!(
        ids.iter().any(|v| *v == kept_id),
        "expected a trace of the kept collection's id, got {captured:?}"
    );
}

#[test]
fn a_hidden_unsubscribed_address_book_is_traced_as_hidden_and_not_kept() {
    let server = MockServer::builder().start();
    let state = server.state();
    with_account(&state, |account| {
        let hidden = account.seed_address_book("Left behind", false);
        account
            .address_books
            .get_mut(&hidden)
            .expect("just seeded")
            .is_subscribed = Some(false);
    });
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");

    let (fanout, captured) = capture(|| Fanout::discover(&client, Parts::ALL));
    let fanout = fanout.expect("the mock answers every listing it is asked for");

    assert!(fanout.address_books.is_empty());
    let names = field(&captured, "name");
    assert!(
        names.contains(&"Left behind"),
        "expected a trace naming the hidden collection, got {captured:?}"
    );
    let messages = field(&captured, "message");
    assert!(
        messages
            .iter()
            .any(|v| v.contains("hidden") && v.contains("isSubscribed")),
        "expected the trace message to say the collection is hidden because \
         of isSubscribed, got {captured:?}"
    );
}
