// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The vCard, iCalendar and iTIP converters that a test gives to the mock.
//!
//! The mock does not map these formats itself. These tests use stub
//! converters, so they show what the mock does with the converter result.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use jmap_mock::MockServer;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::contacts::ContactCard;
use serde_json::{Value, json};

const ACCOUNT_ID: &str = "A1";
const BOB: &str = "mailto:bob@example.net";

fn api(server: &MockServer, body: Value) -> Value {
    let address = server
        .origin()
        .strip_prefix("http://")
        .expect("the mock serves plain HTTP")
        .to_owned();
    let payload = serde_json::to_vec(&body).expect("serialize the request");
    let mut stream = TcpStream::connect(&address).expect("connect to the mock");
    let head = format!(
        "POST /jmap HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(head.as_bytes()).expect("write the head");
    stream.write_all(&payload).expect("write the body");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("read the response");
    let end = response
        .windows(4)
        .position(|chunk| chunk == b"\r\n\r\n")
        .expect("a header block");
    assert!(response.starts_with(b"HTTP/1.1 200"), "status is not 200");
    serde_json::from_slice(&response[end + 4..]).expect("a JSON body")
}

fn add_blob(server: &MockServer, content_type: &str, text: &str) -> String {
    server
        .with_account_mut(server.account_id(), |account| {
            account.add_blob(content_type, text.as_bytes().to_vec())
        })
        .to_string()
}

fn parse(server: &MockServer, capability: &str, method: &str, blob_ids: &[&str]) -> Value {
    let response = api(
        server,
        json!({
            "using": ["urn:ietf:params:jmap:core", capability],
            "methodCalls": [[method, {"accountId": ACCOUNT_ID, "blobIds": blob_ids}, "p1"]],
        }),
    );
    response["methodResponses"][0].clone()
}

fn parse_cards(server: &MockServer, blob_ids: &[&str]) -> Value {
    parse(
        server,
        "urn:ietf:params:jmap:contacts",
        "ContactCard/parse",
        blob_ids,
    )
}

fn parse_events(server: &MockServer, blob_ids: &[&str]) -> Value {
    parse(
        server,
        "urn:ietf:params:jmap:calendars",
        "CalendarEvent/parse",
        blob_ids,
    )
}

/// Creates an event that invites bob, and returns the iTIP bodies the mock records.
fn invite_bob(server: &MockServer) -> Vec<(String, String)> {
    let calendar_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Personal", true)
    });
    let response = api(
        server,
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:calendars"],
            "methodCalls": [["CalendarEvent/set", {
                "accountId": ACCOUNT_ID,
                "sendSchedulingMessages": true,
                "create": {"e1": {
                    "calendarIds": {calendar_id.to_string(): true},
                    "version": "2.0",
                    "uid": "meeting-1",
                    "title": "Design review",
                    "start": "2026-06-01T10:00:00",
                    "participants": {"bob": {
                        "@type": "Participant",
                        "sendTo": {"imip": BOB},
                        "roles": {"attendee": true},
                    }},
                }},
            }, "s1"]],
        }),
    );
    assert!(
        response["methodResponses"][0][1]["created"]["e1"].is_object(),
        "{response:#}"
    );
    server.with_account(server.account_id(), |account| {
        account
            .scheduling_outbox
            .iter()
            .map(|message| (message.recipient.clone(), message.ical.clone()))
            .collect()
    })
}

#[test]
fn contact_card_parse_is_an_unknown_method_without_a_vcard_parser() {
    let server = MockServer::builder().start();
    let blob = add_blob(&server, "text/vcard", "BEGIN:VCARD\r\nEND:VCARD\r\n");
    let response = parse_cards(&server, &[&blob]);
    assert_eq!(response[0], "error", "{response:#}");
    assert_eq!(response[1]["type"], "unknownMethod");
}

#[test]
fn calendar_event_parse_is_an_unknown_method_without_an_ical_parser() {
    let server = MockServer::builder().start();
    let blob = add_blob(
        &server,
        "text/calendar",
        "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
    );
    let response = parse_events(&server, &[&blob]);
    assert_eq!(response[0], "error", "{response:#}");
    assert_eq!(response[1]["type"], "unknownMethod");
}

#[test]
fn calendar_event_set_records_no_itip_message_without_an_itip_writer() {
    let server = MockServer::builder().start();
    assert_eq!(invite_bob(&server), Vec::new());
}

#[test]
fn contact_card_parse_gives_the_blob_text_to_the_vcard_parser() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let server = MockServer::builder()
        .vcard_parser(move |text: &str| {
            log.lock().unwrap().push(text.to_owned());
            text.contains("FN:").then(|| {
                let mut card = ContactCard::default();
                card.uid = Some("urn:uuid:parsed".to_owned());
                card
            })
        })
        .start();
    let good = add_blob(
        &server,
        "text/vcard",
        "BEGIN:VCARD\r\nFN:Team\r\nKIND:group\r\nMEMBER:urn:uuid:m1\r\nEND:VCARD\r\n",
    );
    let bad = add_blob(&server, "text/vcard", "not a card");

    let response = parse_cards(&server, &[&good, &bad, "missing"]);

    assert_eq!(response[0], "ContactCard/parse", "{response:#}");
    let parsed = &response[1]["parsed"][&good];
    assert_eq!(parsed["uid"], "urn:uuid:parsed");
    // The mock reads the group lines itself, as a server that stores them does.
    assert_eq!(parsed["kind"], "group");
    assert_eq!(parsed["members"], json!({"urn:uuid:m1": true}));
    assert_eq!(response[1]["notParsable"], json!([bad]));
    assert_eq!(response[1]["notFound"], json!(["missing"]));
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn calendar_event_parse_gives_the_blob_text_to_the_ical_parser() {
    let server = MockServer::builder()
        .ical_parser(|text: &str| {
            text.contains("VEVENT").then(|| {
                let mut event = CalendarEvent::default();
                event.uid = Some("parsed-event".to_owned());
                event
            })
        })
        .start();
    let good = add_blob(
        &server,
        "text/calendar",
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
    );
    let bad = add_blob(&server, "text/calendar", "not a calendar");

    let response = parse_events(&server, &[&good, &bad]);

    assert_eq!(response[0], "CalendarEvent/parse", "{response:#}");
    assert_eq!(response[1]["parsed"][&good]["uid"], "parsed-event");
    assert_eq!(response[1]["notParsable"], json!([bad]));
}

#[test]
fn calendar_event_set_records_the_itip_text_of_the_writer() {
    let server = MockServer::builder()
        .itip_writer(
            |event: &CalendarEvent, method: &str, recurrence_id: Option<&str>| {
                format!(
                    "{method} {} {recurrence_id:?}",
                    event.uid.as_deref().unwrap_or_default()
                )
            },
        )
        .start();
    assert_eq!(
        invite_bob(&server),
        vec![(BOB.to_owned(), "REQUEST meeting-1 None".to_owned())]
    );
}
