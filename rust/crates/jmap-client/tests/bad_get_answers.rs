// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `event_get` and `contact_get` keep each good object of an answer, and never
//! count an object as good that the answer does not give in full.

use std::sync::Mutex;

use jmap_blocking::transport::{HttpMethod, HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{Client, Credentials};
use jmap_proto::Id;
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
