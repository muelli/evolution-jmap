// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `event_get` and `contact_get` keep each good object of an answer, and never
//! count an object as good that the answer does not give in full.

use std::sync::Mutex;

use jmap_blocking::transport::{HttpMethod, HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{Client, Credentials};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::methods::GetResponse;
use serde_json::{Value, json};

/// A server that gives the arguments of `answers`, one for each API call.
struct Script(Mutex<Vec<Value>>);

impl Transport for Script {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body = match request.method {
            HttpMethod::Get => json!({
                "capabilities": {"urn:ietf:params:jmap:core": {
                    "maxSizeUpload": 50000000, "maxConcurrentUpload": 4,
                    "maxSizeRequest": 10000000, "maxConcurrentRequests": 4,
                    "maxCallsInRequest": 16, "maxObjectsInGet": 500,
                    "maxObjectsInSet": 500, "collationAlgorithms": []
                }},
                "accounts": {},
                "primaryAccounts": {},
                "username": "user@example.com",
                "apiUrl": "https://dav.example.internal/jmap/",
                "downloadUrl": "https://dav.example.internal/d/{accountId}/{blobId}/{name}?accept={type}",
                "uploadUrl": "https://dav.example.internal/u/{accountId}/",
                "eventSourceUrl": "https://dav.example.internal/e/",
                "state": "0"
            }),
            HttpMethod::Post => {
                let sent: Value = serde_json::from_slice(request.body.unwrap()).unwrap();
                let call = &sent["methodCalls"][0];
                let answer = self.0.lock().unwrap().remove(0);
                json!({"methodResponses": [[call[0], answer, call[2]]], "sessionState": "0"})
            }
        };
        Ok(HttpResponse {
            status: 200,
            content_type: Some("application/json".to_owned()),
            body: body.to_string().into_bytes(),
            final_url: request.url.to_owned(),
        })
    }
}

fn client(answers: Vec<Value>) -> Client {
    Client::builder()
        .transport(Script(Mutex::new(answers)))
        .connect("https://dav.example.internal", Credentials::none())
        .unwrap()
}

fn answer(state: &str, list: Value, not_found: Value) -> Value {
    json!({"accountId": "a", "state": state, "list": list, "notFound": not_found})
}

fn listed(response: &GetResponse<CalendarEvent>) -> Vec<&str> {
    let ids = response.list.iter().map(|event| event.id.as_ref());
    ids.map(|id| id.unwrap().as_str()).collect()
}

fn bad(response: &GetResponse<CalendarEvent>) -> Vec<Option<&str>> {
    let ids = response.invalid.iter().map(|bad| bad.id.as_ref());
    ids.map(|id| id.map(Id::as_str)).collect()
}

#[test]
fn a_card_without_an_id_is_a_bad_object() {
    for nameless in [
        json!({"id": null, "@type": "Card"}),
        json!({"@type": "Card"}),
    ] {
        let list = json!([nameless, {"id": "c2", "@type": "Card"}]);
        let client = client(vec![answer("1", list, json!([]))]);

        let response = client
            .contact_get(&Id::new("a"), &[Id::new("c1"), Id::new("c2")])
            .unwrap();

        assert_eq!(response.list.len(), 1);
        assert_eq!(response.list[0].id, Some(Id::new("c2")));
        assert_eq!(response.invalid.len(), 1);
        assert_eq!(response.invalid[0].id, None);
    }
}

/// Two events with a reminder, and what the get that names the reminders answers.
fn reminded(second_state: &str, second: Value, not_found: Value) -> GetResponse<CalendarEvent> {
    let alert = json!({"@type": "Alert", "action": "display"});
    let first = json!([
        {"id": "e1", "@type": "Event", "alerts": {"k1": alert}},
        {"id": "e2", "@type": "Event", "alerts": {"k1": alert}},
        {"id": "e3", "@type": "Event"},
    ]);
    let client = client(vec![
        answer("1", first, json!([])),
        answer(second_state, second, not_found),
    ]);
    let ids = ["e1", "e2", "e3"].map(Id::new);
    client.event_get(&Id::new("a"), &ids).unwrap()
}

#[test]
fn an_event_whose_reminders_are_not_answered_is_a_bad_object() {
    let good = json!({"id": "e2", "alerts": {"k1": {"@type": "Alert", "action": "display", "iCalendar": {"name": "valarm"}}}});
    for unusable in [
        json!([good]),
        json!([{"id": "e1", "alerts": 7}, good]),
        json!([{"id": null, "alerts": {}}, good]),
        json!([{"id": "e1", "alerts": null}, good]),
        json!([{"id": "e1", "alerts": {"k1": null}}, good]),
    ] {
        let response = reminded("1", unusable, json!([]));
        assert_eq!(listed(&response), ["e2", "e3"]);
        assert_eq!(bad(&response), [Some("e1")]);
        let alerts = response.list[0].alerts.as_ref().unwrap();
        assert_eq!(alerts["k1"]["iCalendar"]["name"], "valarm");
    }
}

#[test]
fn an_event_that_is_gone_at_the_get_of_its_reminders_is_not_found() {
    let second = json!([{"id": "e2", "alerts": {"k1": {"@type": "Alert", "action": "display"}}}]);
    let response = reminded("2", second, json!(["e1"]));
    assert_eq!(listed(&response), ["e2", "e3"]);
    assert_eq!(response.not_found, [Id::new("e1")]);
    assert!(response.invalid.is_empty(), "{:?}", response.invalid);
}

/// Another client can remove the reminders between the two gets.
#[test]
fn an_event_that_changed_between_the_gets_keeps_its_first_reminders() {
    let second = json!([
        {"id": "e1"},
        {"id": "e2", "alerts": {"k1": {"@type": "Alert", "action": "email"}}},
    ]);
    let response = reminded("2", second, json!([]));
    assert_eq!(listed(&response), ["e1", "e2", "e3"]);
    assert!(response.invalid.is_empty(), "{:?}", response.invalid);
    for event in &response.list[..2] {
        assert_eq!(event.alerts.as_ref().unwrap()["k1"]["action"], "display");
    }
}
