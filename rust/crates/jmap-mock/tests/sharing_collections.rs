// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify shared-account collection visibility and write restrictions.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;

use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, CalendarRights};
use jmap_proto::contacts::{AddressBookRights, ContactCard};
use jmap_proto::mail::MailboxRights;
use serde_json::{Value, json};

struct ShareFixture {
    server: MockServer,
    shared_account_id: Id,
    shared_mailbox_id: Id,
    shared_book_id: Id,
    shared_calendar_id: Id,
}

fn api(server: &MockServer, authorization: Option<&str>, body: Value) -> Value {
    let address = server
        .origin()
        .strip_prefix("http://")
        .expect("the mock serves plain HTTP")
        .to_owned();
    let mut stream = TcpStream::connect(&address).expect("connect to the mock");

    let payload = serde_json::to_vec(&body).expect("serialize API request");
    let mut headers = format!(
        "POST /jmap HTTP/1.1\r\n\
         Host: {address}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n",
        payload.len()
    );
    if let Some(authorization) = authorization {
        headers.push_str(&format!("Authorization: {authorization}\r\n"));
    }
    headers.push_str("Connection: close\r\n\r\n");

    stream.write_all(headers.as_bytes()).expect("write headers");
    stream.write_all(&payload).expect("write body");
    stream.flush().expect("flush request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the response");

    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("a response with a header block");
    assert!(head.contains("200"), "{head}");
    serde_json::from_str(body).expect("a response JSON body")
}

fn get_json(server: &MockServer, authorization: Option<&str>, path: &str) -> Value {
    let address = server
        .origin()
        .strip_prefix("http://")
        .expect("the mock serves plain HTTP")
        .to_owned();
    let mut stream = TcpStream::connect(&address).expect("connect to the mock");

    let mut request = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {address}\r\n"
    );
    if let Some(authorization) = authorization {
        request.push_str(&format!("Authorization: {authorization}\r\n"));
    }
    request.push_str("Connection: close\r\n\r\n");

    stream
        .write_all(request.as_bytes())
        .expect("write request bytes");
    stream.flush().expect("flush request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read response bytes");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("response has a header block");
    assert!(head.contains("200"), "{head}");
    serde_json::from_str(body).expect("session JSON body")
}

fn share_fixture() -> ShareFixture {
    let owner_principal = Id::from("P-owner");
    let grantee_principal = Id::from("P-grantee");
    let shared_account_id = Id::from("A2");

    let server = MockServer::builder()
        .bearer_token_as("grantee-token", grantee_principal.clone())
        .start();

    let (shared_mailbox_id, shared_book_id, shared_calendar_id) = {
        let state = server.state();
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        {
            let account = state
                .account_mut(&server.account_id())
                .expect("default account exists");
            account.current_user_principal_id = Some(grantee_principal.clone());
        }

        let shared = state.add_account(shared_account_id.clone(), "owner@example.test");
        shared.is_personal = false;
        shared.current_user_principal_id = Some(owner_principal);

        let shared_mailbox_id =
            shared.seed_mailbox("Shared Inbox", Some(jmap_proto::mail::role::INBOX));
        let _private_mailbox_id = shared.seed_mailbox("Private", None);
        let shared_book_id = shared.seed_address_book("Shared", false);
        let _private_book_id = shared.seed_address_book("Private", false);
        let shared_calendar_id = shared.seed_calendar("Shared", false);
        let _private_calendar_id = shared.seed_calendar("Private", false);

        let mailbox = shared
            .mailboxes
            .get_mut(&shared_mailbox_id)
            .expect("shared mailbox exists");
        mailbox.share_with = Some(BTreeMap::from([(
            grantee_principal.clone(),
            MailboxRights::read_only(),
        )]));

        let address_book = shared
            .address_books
            .get_mut(&shared_book_id)
            .expect("shared address book exists");
        address_book.share_with = Some(BTreeMap::from([(
            grantee_principal.clone(),
            AddressBookRights::read_only(),
        )]));

        let calendar = shared
            .calendars
            .get_mut(&shared_calendar_id)
            .expect("shared calendar exists");
        calendar.share_with = Some(BTreeMap::from([(
            grantee_principal,
            CalendarRights::read_only(),
        )]));

        (shared_mailbox_id, shared_book_id, shared_calendar_id)
    };

    ShareFixture {
        server,
        shared_account_id,
        shared_mailbox_id,
        shared_book_id,
        shared_calendar_id,
    }
}

#[test]
fn grantee_sees_only_granted_collections_with_my_rights() {
    let fixture = share_fixture();
    let account_id = fixture.shared_account_id.to_string();

    let session = get_json(
        &fixture.server,
        Some("Bearer grantee-token"),
        "/.well-known/jmap",
    );
    assert_eq!(session["accounts"]["A2"]["isPersonal"], json!(false));
    assert_eq!(
        session["accounts"]["A2"]["name"],
        json!("owner@example.test")
    );

    let response = api(
        &fixture.server,
        Some("Bearer grantee-token"),
        json!({
            "using": [
                "urn:ietf:params:jmap:core",
                "urn:ietf:params:jmap:mail",
                "urn:ietf:params:jmap:contacts",
                "urn:ietf:params:jmap:calendars"
            ],
            "methodCalls": [
                ["Mailbox/get", {"accountId": account_id, "properties": ["id", "name", "myRights"]}, "m1"],
                ["AddressBook/get", {"accountId": "A2", "properties": ["id", "name", "myRights"]}, "ab1"],
                ["Calendar/get", {"accountId": "A2", "properties": ["id", "name", "myRights"]}, "c1"]
            ]
        }),
    );

    assert_eq!(response["methodResponses"][0][0], "Mailbox/get");
    assert_eq!(response["methodResponses"][1][0], "AddressBook/get");
    assert_eq!(response["methodResponses"][2][0], "Calendar/get");

    let mailbox_list = response["methodResponses"][0][1]["list"]
        .as_array()
        .expect("mailbox list");
    assert_eq!(mailbox_list.len(), 1);
    assert_eq!(
        mailbox_list[0]["id"],
        json!(fixture.shared_mailbox_id.as_str())
    );
    assert_eq!(mailbox_list[0]["myRights"]["mayReadItems"], json!(true));

    let book_list = response["methodResponses"][1][1]["list"]
        .as_array()
        .expect("address book list");
    assert_eq!(book_list.len(), 1);
    assert_eq!(book_list[0]["id"], json!(fixture.shared_book_id.as_str()));
    assert_eq!(book_list[0]["myRights"]["mayRead"], json!(true));

    let calendar_list = response["methodResponses"][2][1]["list"]
        .as_array()
        .expect("calendar list");
    assert_eq!(calendar_list.len(), 1);
    assert_eq!(
        calendar_list[0]["id"],
        json!(fixture.shared_calendar_id.as_str())
    );
    assert_eq!(calendar_list[0]["myRights"]["mayReadItems"], json!(true));
}

#[test]
fn grantee_writes_past_collection_rights_are_forbidden() {
    let fixture = share_fixture();
    let mailbox_id = fixture.shared_mailbox_id.to_string();
    let book_id = fixture.shared_book_id.to_string();
    let calendar_id = fixture.shared_calendar_id.to_string();

    let response = api(
        &fixture.server,
        Some("Bearer grantee-token"),
        json!({
            "using": [
                "urn:ietf:params:jmap:core",
                "urn:ietf:params:jmap:mail",
                "urn:ietf:params:jmap:contacts",
                "urn:ietf:params:jmap:calendars"
            ],
            "methodCalls": [
                ["Mailbox/set", {"accountId": "A2", "update": {mailbox_id.clone(): {"name": "Renamed"}}}, "m1"],
                ["AddressBook/set", {"accountId": "A2", "update": {book_id.clone(): {"name": "Renamed"}}}, "ab1"],
                ["Calendar/set", {"accountId": "A2", "update": {calendar_id.clone(): {"name": "Renamed"}}}, "c1"]
            ]
        }),
    );

    assert_eq!(response["methodResponses"][0][0], "Mailbox/set");
    assert_eq!(response["methodResponses"][1][0], "AddressBook/set");
    assert_eq!(response["methodResponses"][2][0], "Calendar/set");

    assert_eq!(
        response["methodResponses"][0][1]["notUpdated"][mailbox_id.as_str()]["type"],
        json!("forbidden")
    );
    assert_eq!(
        response["methodResponses"][1][1]["notUpdated"][book_id.as_str()]["type"],
        json!("forbidden")
    );
    assert_eq!(
        response["methodResponses"][2][1]["notUpdated"][calendar_id.as_str()]["type"],
        json!("forbidden")
    );
}

/// A real server checks the right again at the destroy. The caller here is not a
/// different principal, so `shareWith` does not tell its rights.
#[test]
fn a_collection_without_the_delete_right_is_not_destroyed() {
    let server = MockServer::builder().start();
    for method in ["Calendar/set", "AddressBook/set"] {
        let set = |arguments: Value| {
            let mut arguments = arguments;
            arguments["accountId"] = json!(server.account_id());
            let body = json!({
                "using": [
                    "urn:ietf:params:jmap:core",
                    "urn:ietf:params:jmap:calendars",
                    "urn:ietf:params:jmap:contacts",
                ],
                "methodCalls": [[method, arguments, "0"]],
            });
            api(&server, None, body)["methodResponses"][0][1].clone()
        };
        let created = set(json!({"create": {"c": {
            "name": "Team",
            "myRights": {"mayRead": true, "mayDelete": true},
        }}}));
        let id = created["created"]["c"]["id"].as_str().expect("an id");
        let rights = json!({"mayRead": true, "mayDelete": false});
        set(json!({"update": {id: {"myRights": rights}}}));

        let refused = set(json!({"destroy": [id]}));
        assert_eq!(refused["notDestroyed"][id]["type"], "forbidden", "{method}");

        set(json!({"update": {id: {"myRights": {"mayDelete": true}}}}));
        let destroyed = set(json!({"destroy": [id]}));
        assert_eq!(destroyed["destroyed"], json!([id]), "{method}");
    }
}

#[test]
fn grantee_contact_card_access_follows_address_book_rights() {
    let owner_principal = Id::from("P-owner");
    let grantee_principal = Id::from("P-grantee");
    let server = MockServer::builder()
        .bearer_token_as("grantee-token", grantee_principal.clone())
        .bearer_token_as("owner-token", owner_principal.clone())
        .start();

    let (rw_book, ro_book, private_book, rw_card, ro_card, private_card) = {
        let state = server.state();
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shared = state.add_account("A2", "owner@example.test");
        shared.is_personal = false;
        shared.current_user_principal_id = Some(owner_principal);

        let rw_book = shared.seed_address_book("Shared RW", false);
        let ro_book = shared.seed_address_book("Shared RO", false);
        let private_book = shared.seed_address_book("Private", false);

        shared.address_books.get_mut(&rw_book).unwrap().share_with = Some(BTreeMap::from([(
            grantee_principal.clone(),
            AddressBookRights::read_only().with_may_write(true),
        )]));
        shared.address_books.get_mut(&ro_book).unwrap().share_with = Some(BTreeMap::from([(
            grantee_principal,
            AddressBookRights::read_only(),
        )]));

        let mut seed_card = |book: &Id, full_name: &str| {
            let id = shared.contact_cards.alloc_id();
            let mut card = ContactCard::default();
            card.id = Some(id.clone());
            card.card_type = Some("Card".to_owned());
            card.version = Some("1.0".to_owned());
            card.address_book_ids = Some(BTreeMap::from([(book.clone(), true)]));
            let mut name = jmap_proto::contacts::Name::default();
            name.full = Some(full_name.to_owned());
            card.name = Some(name);
            shared.contact_cards.seed_with_id(id.clone(), card);
            id
        };
        let rw_card = seed_card(&rw_book, "RW Card");
        let ro_card = seed_card(&ro_book, "RO Card");
        let private_card = seed_card(&private_book, "Private Card");

        (
            rw_book,
            ro_book,
            private_book,
            rw_card,
            ro_card,
            private_card,
        )
    };

    // Grantee reads only cards in shared books.
    let read = api(
        &server,
        Some("Bearer grantee-token"),
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
            "methodCalls": [
                ["ContactCard/query", {"accountId": "A2"}, "q1"],
                ["ContactCard/get", {"accountId": "A2", "ids": [rw_card.as_str(), ro_card.as_str(), private_card.as_str()]}, "g1"]
            ]
        }),
    );
    let query_ids = read["methodResponses"][0][1]["ids"].as_array().unwrap();
    assert!(query_ids.contains(&json!(rw_card.as_str())), "{read}");
    assert!(query_ids.contains(&json!(ro_card.as_str())), "{read}");
    assert!(
        !query_ids.contains(&json!(private_card.as_str())),
        "private card leaked in query: {read}"
    );
    assert_eq!(
        read["methodResponses"][1][1]["notFound"],
        json!([private_card.as_str()]),
        "private card leaked in get: {read}"
    );

    // Grantee cannot write to read-only or private books, nor move into them.
    let refused = api(
        &server,
        Some("Bearer grantee-token"),
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
            "methodCalls": [[
                "ContactCard/set",
                {
                    "accountId": "A2",
                    "create": {
                        "in_ro": {
                            "addressBookIds": {ro_book.as_str(): true},
                            "name": {"full": "No RO Create"}
                        },
                        "in_priv": {
                            "addressBookIds": {private_book.as_str(): true},
                            "name": {"full": "No Private Create"}
                        }
                    },
                    "update": {
                        ro_card.as_str(): {"name/full": "No RO Update"},
                        private_card.as_str(): {"name/full": "No Private Update"},
                        rw_card.as_str(): {"addressBookIds": {ro_book.as_str(): true}}
                    },
                    "destroy": [ro_card.as_str(), private_card.as_str()]
                },
                "s1"
            ]]
        }),
    );
    let res = &refused["methodResponses"][0][1];
    assert_eq!(
        res["notCreated"]["in_ro"]["type"],
        json!("forbidden"),
        "{res}"
    );
    assert_eq!(
        res["notCreated"]["in_priv"]["type"],
        json!("forbidden"),
        "{res}"
    );
    assert_eq!(
        res["notUpdated"][ro_card.as_str()]["type"],
        json!("forbidden"),
        "{res}"
    );
    assert_eq!(
        res["notUpdated"][private_card.as_str()]["type"],
        json!("forbidden"),
        "{res}"
    );
    assert_eq!(
        res["notUpdated"][rw_card.as_str()]["type"],
        json!("forbidden"),
        "{res}"
    );
    assert_eq!(
        res["notDestroyed"][ro_card.as_str()]["type"],
        json!("forbidden"),
        "{res}"
    );
    assert_eq!(
        res["notDestroyed"][private_card.as_str()]["type"],
        json!("forbidden"),
        "{res}"
    );

    // Grantee can create, update, and destroy in the writable shared book.
    let allowed = api(
        &server,
        Some("Bearer grantee-token"),
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
            "methodCalls": [[
                "ContactCard/set",
                {
                    "accountId": "A2",
                    "create": {
                        "in_rw": {
                            "addressBookIds": {rw_book.as_str(): true},
                            "name": {"full": "Created By Grantee"}
                        }
                    },
                    "update": {
                        rw_card.as_str(): {"name/full": "Updated By Grantee"}
                    }
                },
                "s2"
            ]]
        }),
    );
    let created_id = allowed["methodResponses"][0][1]["created"]["in_rw"]["id"]
        .as_str()
        .expect("grantee created card in writable book")
        .to_owned();
    assert!(
        allowed["methodResponses"][0][1]["updated"]
            .get(rw_card.as_str())
            .is_some(),
        "{allowed}"
    );

    // Owner ends the share; grantee can no longer update or destroy either card.
    api(
        &server,
        Some("Bearer owner-token"),
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
            "methodCalls": [[
                "AddressBook/set",
                {"accountId": "A2", "update": {rw_book.as_str(): {"shareWith": null}}},
                "unshare"
            ]]
        }),
    );
    let after_end = api(
        &server,
        Some("Bearer grantee-token"),
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
            "methodCalls": [[
                "ContactCard/set",
                {
                    "accountId": "A2",
                    "update": {rw_card.as_str(): {"name/full": "After Unshare"}},
                    "destroy": [created_id.as_str()]
                },
                "s3"
            ]]
        }),
    );
    let res = &after_end["methodResponses"][0][1];
    assert_eq!(
        res["notUpdated"][rw_card.as_str()]["type"],
        json!("forbidden"),
        "{res}"
    );
    assert_eq!(
        res["notDestroyed"][created_id.as_str()]["type"],
        json!("forbidden"),
        "{res}"
    );

    // Owner keeps full write access after ending the share.
    let owner_write = api(
        &server,
        Some("Bearer owner-token"),
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
            "methodCalls": [[
                "ContactCard/set",
                {"accountId": "A2", "destroy": [created_id.as_str()]},
                "s4"
            ]]
        }),
    );
    assert_eq!(
        owner_write["methodResponses"][0][1]["destroyed"],
        json!([created_id]),
        "{owner_write}"
    );
}

#[test]
fn grantee_cannot_move_calendar_event_into_unshared_calendar() {
    let owner_principal = Id::from("P-owner");
    let grantee_principal = Id::from("P-grantee");
    let server = MockServer::builder()
        .bearer_token_as("grantee-token", grantee_principal.clone())
        .start();

    let (rw_cal, private_cal, event_id) = {
        let state = server.state();
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shared = state.add_account("A2", "owner@example.test");
        shared.is_personal = false;
        shared.current_user_principal_id = Some(owner_principal);

        let rw_cal = shared.seed_calendar("Shared RW", false);
        let private_cal = shared.seed_calendar("Private", false);
        shared.calendars.get_mut(&rw_cal).unwrap().share_with = Some(BTreeMap::from([(
            grantee_principal,
            CalendarRights::read_only().with_may_write_all(true),
        )]));

        let mut event = CalendarEvent::default();
        event.title = Some("Move Target".to_owned());
        event.start = Some("2026-08-01T10:00:00".to_owned());
        event.version = Some("2.0".to_owned());
        event.calendar_ids = Some(BTreeMap::from([(rw_cal.clone(), true)]));
        let event_id = shared.seed_calendar_event(event);

        (rw_cal, private_cal, event_id)
    };

    let response = api(
        &server,
        Some("Bearer grantee-token"),
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:calendars"],
            "methodCalls": [[
                "CalendarEvent/set",
                {
                    "accountId": "A2",
                    "update": {
                        event_id.as_str(): {
                            "calendarIds": {private_cal.as_str(): true}
                        }
                    }
                },
                "u1"
            ]]
        }),
    );
    assert_eq!(
        response["methodResponses"][0][1]["notUpdated"][event_id.as_str()]["type"],
        json!("forbidden"),
        "moving event from {rw_cal} into unshared {private_cal} must be forbidden: {response}"
    );
}
