// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify the `--bearer-identity` flag of `jmap-mockd`.

use serde_json::{Value, json};

mod common;

use common::Mockd;

const BOB_TOKEN: &str = "bob-token";

fn api(mockd: &Mockd, headers: &[&str], calls: Value) -> Value {
    let body = json!({
        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts",
                  "urn:ietf:params:jmap:principals"],
        "methodCalls": calls,
    });
    let payload = serde_json::to_vec(&body).expect("serialize API request");
    let (status, _, body) = if headers.is_empty() {
        mockd.request("POST", "/jmap", &payload)
    } else {
        mockd.request_with_headers("POST", "/jmap", &payload, headers)
    };
    assert!(status.contains("200"), "{status}");
    let response: Value = serde_json::from_str(&body).expect("a response JSON body");
    response["methodResponses"][0].clone()
}

fn as_bob_get(mockd: &Mockd, book: &str) -> Value {
    let header = format!("Authorization: Bearer {BOB_TOKEN}");
    api(
        mockd,
        &[&header],
        json!([["AddressBook/get", {"accountId": "A1", "ids": [book]}, "g"]]),
    )
}

#[test]
fn a_bearer_identity_acts_as_that_principal_and_other_requests_stay_open() {
    let mockd = Mockd::spawn(&["--bearer-identity", "bob-token:bob@example.com"]);

    let found = api(
        &mockd,
        &[],
        json!([["Principal/query", {"accountId": "A1", "filter": {"email": "bob@example.com"}}, "q"]]),
    );
    let bob = found[1]["ids"][0]
        .as_str()
        .expect("the principal id of bob")
        .to_owned();
    let created = api(
        &mockd,
        &[],
        json!([["AddressBook/set", {"accountId": "A1", "create": {"b": {"name": "Shared"}}}, "s"]]),
    );
    let book = created[1]["created"]["b"]["id"]
        .as_str()
        .expect("an anonymous request still creates")
        .to_owned();

    let before = as_bob_get(&mockd, &book);
    assert_eq!(
        before[0], "error",
        "bob sees a book that is not shared: {before}"
    );

    let rights = json!({"mayRead": true, "mayWrite": false, "mayShare": false, "mayDelete": false});
    api(
        &mockd,
        &[],
        json!([["AddressBook/set",
                {"accountId": "A1", "update": {&book: {(format!("shareWith/{bob}")): rights}}},
                "u"]]),
    );
    let after = as_bob_get(&mockd, &book);
    assert_eq!(after[0], "AddressBook/get", "{after}");
    let my_rights = &after[1]["list"][0]["myRights"];
    assert_eq!(my_rights["mayRead"], json!(true), "{after}");
    assert_eq!(my_rights["mayWrite"], json!(false), "{after}");
}
