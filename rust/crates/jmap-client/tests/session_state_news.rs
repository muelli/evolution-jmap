// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A changed `sessionState` is told one time for each new value.
//!
//! A share changes the session state of the sharee, and only a new session
//! shows the shared account. The backends ask for a new session when this
//! function gives a value.

use jmap_blocking::{Client, Credentials};
use jmap_mock::MockServer;
use serde_json::json;

fn set_session_state(server: &MockServer, value: u64) {
    server.state().lock().unwrap().session_state = value;
}

#[test]
fn the_state_of_the_first_session_is_not_news() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    client.echo(json!({})).unwrap();

    assert_eq!(client.take_new_session_state(), None);
}

#[test]
fn a_changed_session_state_is_told_one_time() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    set_session_state(&server, 2);
    client.echo(json!({})).unwrap();

    assert_eq!(
        client
            .take_new_session_state()
            .map(|s| s.as_str().to_owned()),
        Some("2".to_owned())
    );
    client.echo(json!({})).unwrap();
    assert_eq!(client.take_new_session_state(), None);
}

#[test]
fn each_new_value_is_told_again() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    set_session_state(&server, 2);
    client.echo(json!({})).unwrap();
    assert!(client.take_new_session_state().is_some());

    set_session_state(&server, 3);
    client.echo(json!({})).unwrap();
    assert_eq!(
        client
            .take_new_session_state()
            .map(|s| s.as_str().to_owned()),
        Some("3".to_owned())
    );
}

#[test]
fn a_session_refresh_does_not_hide_the_news() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    set_session_state(&server, 2);
    client.refresh_session().unwrap();

    assert_eq!(
        client
            .take_new_session_state()
            .map(|s| s.as_str().to_owned()),
        Some("2".to_owned())
    );
}
