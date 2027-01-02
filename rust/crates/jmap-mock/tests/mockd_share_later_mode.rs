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

fn api_with_headers(mockd: &Mockd, headers: &[&str], calls: Value) -> Value {
    let payload = serde_json::to_vec(&json!({"using": USING, "methodCalls": calls}))
        .expect("serialize API request");
    let (status, _, body) = if headers.is_empty() {
        mockd.request("POST", "/jmap", &payload)
    } else {
        mockd.request_with_headers("POST", "/jmap", &payload, headers)
    };
    assert!(status.contains("200"), "{status}");
    serde_json::from_str(&body).expect("a response JSON body")
}

fn shared_calendar_id(mockd: &Mockd, headers: &[&str]) -> String {
    let response = api_with_headers(
        mockd,
        headers,
        json!([["Calendar/get", {"accountId": "A2"}, "g"]]),
    );
    response["methodResponses"][0][1]["list"]
        .as_array()
        .expect("calendars")
        .iter()
        .find(|cal| cal["name"] == "Shared")
        .and_then(|cal| cal["id"].as_str())
        .expect("the seeded Shared calendar")
        .to_owned()
}

#[test]
fn a_withdrawn_share_refuses_contact_and_calendar_writes_from_the_user() {
    let mockd = Mockd::spawn(&[
        "--share-later",
        "--bearer-identity",
        "owner-token:owner@example.test",
    ]);
    let owner = ["Authorization: Bearer owner-token"];
    let book_id = shared_book_id(&mockd);
    let cal_id = shared_calendar_id(&mockd, &owner);

    // Owner seeds a contact before the share starts.
    let created = api_with_headers(
        &mockd,
        &owner,
        json!([[
            "ContactCard/set",
            {
                "accountId": "A2",
                "create": {
                    "c1": {
                        "@type": "Card",
                        "version": "1.0",
                        "uid": "owner-card",
                        "addressBookIds": {book_id.clone(): true},
                        "name": {"full": "Owner Contact"}
                    }
                }
            },
            "c"
        ]]),
    );
    let card_id = created["methodResponses"][0][1]["created"]["c1"]["id"]
        .as_str()
        .expect("owner created card")
        .to_owned();

    // Seeded calendar event id.
    let events = api_with_headers(
        &mockd,
        &owner,
        json!([["CalendarEvent/get", {"accountId": "A2"}, "eg"]]),
    );
    let event_id = events["methodResponses"][0][1]["list"][0]["id"]
        .as_str()
        .expect("seeded event")
        .to_owned();

    // Owner grants read+write on both the address book and the calendar.
    api_with_headers(
        &mockd,
        &owner,
        json!([
            [
                "AddressBook/set",
                {
                    "accountId": "A2",
                    "update": {book_id.clone(): {"shareWith": {"P-grantee": {"mayRead": true, "mayWrite": true}}}}
                },
                "ab"
            ],
            [
                "Calendar/set",
                {
                    "accountId": "A2",
                    "update": {cal_id.clone(): {"shareWith": {"P-grantee": {"mayReadItems": true, "mayWriteAll": true}}}}
                },
                "cal"
            ]
        ]),
    );

    // While shared, the anonymous user can read and update both items.
    let while_shared = api(
        &mockd,
        json!([
            ["ContactCard/set", {"accountId": "A2", "update": {card_id.clone(): {"name/full": "Updated While Shared"}}}, "u1"],
            ["CalendarEvent/set", {"accountId": "A2", "update": {event_id.clone(): {"title": "Updated While Shared", "version": "2.0"}}}, "u2"]
        ]),
    );
    assert!(
        while_shared["methodResponses"][0][1]["updated"]
            .get(&card_id)
            .is_some(),
        "contact update while shared must succeed: {while_shared}"
    );
    assert!(
        while_shared["methodResponses"][1][1]["updated"]
            .get(&event_id)
            .is_some(),
        "event update while shared must succeed: {while_shared}"
    );

    // Partial withdrawal: withdraw only the address book share while the calendar stays shared.
    api_with_headers(
        &mockd,
        &owner,
        json!([[
            "AddressBook/set",
            {"accountId": "A2", "update": {book_id.clone(): {"shareWith": null}}},
            "unshare-book"
        ]]),
    );

    let partial = api(
        &mockd,
        json!([
            [
                "ContactCard/set",
                {
                    "accountId": "A2",
                    "create": {
                        "c2": {
                            "@type": "Card",
                            "version": "1.0",
                            "addressBookIds": {book_id.clone(): true},
                            "name": {"full": "Must Fail"}
                        }
                    },
                    "update": {card_id.clone(): {"name/full": "After Book Unshared"}},
                    "destroy": [card_id.clone()]
                },
                "cs"
            ],
            ["ContactCard/get", {"accountId": "A2", "ids": [card_id.clone()]}, "cg"]
        ]),
    );
    assert_eq!(
        partial["methodResponses"][0][1]["notCreated"]["c2"]["type"],
        json!("forbidden"),
        "create in unshared book must be forbidden: {partial}"
    );
    assert_eq!(
        partial["methodResponses"][0][1]["notUpdated"][&card_id]["type"],
        json!("forbidden"),
        "update in unshared book must be forbidden: {partial}"
    );
    assert_eq!(
        partial["methodResponses"][0][1]["notDestroyed"][&card_id]["type"],
        json!("forbidden"),
        "destroy in unshared book must be forbidden: {partial}"
    );
    assert_eq!(
        partial["methodResponses"][1][1]["notFound"],
        json!([card_id.clone()]),
        "unshared card must not be readable: {partial}"
    );

    // Full withdrawal: withdraw the remaining calendar share so A2 leaves the session.
    api_with_headers(
        &mockd,
        &owner,
        json!([[
            "Calendar/set",
            {"accountId": "A2", "update": {cal_id.clone(): {"shareWith": null}}},
            "unshare-cal"
        ]]),
    );

    let after_full = api(
        &mockd,
        json!([
            ["ContactCard/set", {"accountId": "A2", "update": {card_id.clone(): {"name/full": "After Full Unshare"}}}, "cs"],
            ["ContactCard/get", {"accountId": "A2", "ids": [card_id.clone()]}, "cg"],
            ["CalendarEvent/set", {"accountId": "A2", "update": {event_id.clone(): {"title": "After Full Unshare"}}}, "es"],
            ["CalendarEvent/get", {"accountId": "A2", "ids": [event_id.clone()]}, "eg"]
        ]),
    );
    for idx in 0..4 {
        assert_eq!(
            after_full["methodResponses"][idx][0],
            json!("error"),
            "call {idx} after full withdrawal must error: {after_full}"
        );
        assert_eq!(
            after_full["methodResponses"][idx][1]["type"],
            json!("accountNotFound"),
            "call {idx} after full withdrawal must return accountNotFound: {after_full}"
        );
    }

    // Owner still reads the untouched card and can still write to A2.
    let owner_check = api_with_headers(
        &mockd,
        &owner,
        json!([["ContactCard/get", {"accountId": "A2", "ids": [card_id.clone()]}, "og"]]),
    );
    assert_eq!(
        owner_check["methodResponses"][0][1]["list"][0]["name"]["full"],
        json!("Updated While Shared"),
        "refused writes must not have modified the card: {owner_check}"
    );
}
