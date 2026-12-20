// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify `jmap-mockd --share-later`: the shared account shows in the
//! session only while it shares something, as on Stalwart.
//!
//! A share changes the session `state` of the sharee, and every API response
//! carries the new value (RFC 8620 §2, §3.4). A withdrawal changes it again.

use serde_json::{Value, json};

mod common;

use common::Mockd;

const USING: [&str; 3] = [
    "urn:ietf:params:jmap:core",
    "urn:ietf:params:jmap:contacts",
    "urn:ietf:params:jmap:calendars",
];

fn api(mockd: &Mockd, calls: Value) -> Value {
    let payload = serde_json::to_vec(&json!({"using": USING, "methodCalls": calls}))
        .expect("serialize API request");
    let (status, _, body) = mockd.request("POST", "/jmap", &payload);
    assert!(status.contains("200"), "{status}");
    serde_json::from_str(&body).expect("a response JSON body")
}

fn session(mockd: &Mockd) -> Value {
    let (status, _, body) = mockd.request("GET", "/.well-known/jmap", b"");
    assert!(status.contains("200"), "{status}");
    serde_json::from_str(&body).expect("a session JSON body")
}

fn shared_book_id(mockd: &Mockd) -> String {
    let response = api(
        mockd,
        json!([["AddressBook/get", {"accountId": "A2"}, "g"]]),
    );
    response["methodResponses"][0][1]["list"]
        .as_array()
        .expect("address books")
        .iter()
        .find(|book| book["name"] == "Shared")
        .and_then(|book| book["id"].as_str())
        .expect("the seeded Shared book")
        .to_owned()
}

fn set_share(mockd: &Mockd, book_id: &str, share_with: Value) -> Value {
    let response = api(
        mockd,
        json!([[
            "AddressBook/set",
            {"accountId": "A2", "update": {book_id: {"shareWith": share_with}}},
            "s"
        ]]),
    );
    assert!(
        response["methodResponses"][0][1]["updated"]
            .get(book_id)
            .is_some(),
        "{response}"
    );
    response
}

#[test]
fn the_shared_account_is_not_in_the_session_before_a_share() {
    let mockd = Mockd::spawn(&["--share-later"]);

    let session = session(&mockd);

    assert!(session["accounts"].get("A1").is_some(), "{session}");
    assert!(session["accounts"].get("A2").is_none(), "{session}");
    let response = api(
        &mockd,
        json!([["AddressBook/get", {"accountId": "A2", "properties": ["shareWith"]}, "g"]]),
    );
    let shared = response["methodResponses"][0][1]["list"]
        .as_array()
        .expect("address books")
        .iter()
        .any(|book| book["shareWith"].is_object());
    assert!(!shared, "no seeded collection shares anything: {response}");
}

#[test]
fn a_share_lists_the_account_and_changes_the_session_state() {
    let mockd = Mockd::spawn(&["--share-later"]);
    let before = session(&mockd)["state"].clone();
    let book_id = shared_book_id(&mockd);

    let response = set_share(&mockd, &book_id, json!({"P-grantee": {"mayRead": true}}));

    let after = session(&mockd);
    assert_eq!(
        after["accounts"]["A2"]["isPersonal"],
        json!(false),
        "{after}"
    );
    assert_ne!(after["state"], before, "a share changes the session state");
    assert_eq!(
        response["sessionState"], after["state"],
        "the response of the share carries the new session state"
    );
}

#[test]
fn a_withdrawn_share_removes_the_account_and_changes_the_state_again() {
    let mockd = Mockd::spawn(&["--share-later"]);
    let book_id = shared_book_id(&mockd);
    set_share(&mockd, &book_id, json!({"P-grantee": {"mayRead": true}}));
    let shared = session(&mockd)["state"].clone();

    set_share(&mockd, &book_id, Value::Null);

    let after = session(&mockd);
    assert!(after["accounts"].get("A2").is_none(), "{after}");
    assert_ne!(
        after["state"], shared,
        "a withdrawal changes the session state"
    );
}

#[test]
fn a_rename_without_a_share_change_keeps_the_session_state() {
    let mockd = Mockd::spawn(&["--share-later"]);
    let before = session(&mockd)["state"].clone();
    let book_id = shared_book_id(&mockd);

    api(
        &mockd,
        json!([[
            "AddressBook/set",
            {"accountId": "A2", "update": {book_id: {"name": "Renamed"}}},
            "s"
        ]]),
    );

    assert_eq!(session(&mockd)["state"], before);
}

#[test]
fn help_lists_the_share_later_flag() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_jmap-mockd"))
        .arg("--help")
        .output()
        .expect("run jmap-mockd --help");
    let stderr = String::from_utf8(output.stderr).expect("utf8 help output");

    assert!(stderr.contains("[--share-later]"), "{stderr}");
}
