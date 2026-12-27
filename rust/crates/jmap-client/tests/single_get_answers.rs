// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A read of one object by its id never gives an object with an other id.

use std::sync::Mutex;

use jmap_blocking::transport::{HttpMethod, HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{Client, Credentials, Error};
use jmap_proto::Id;
use serde_json::{Value, json};

/// A server that gives the arguments of `answers`, one for each API call.
struct Script(Mutex<Vec<Value>>);

impl Transport for Script {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body = match request.method {
            HttpMethod::Get => json!({
                "capabilities": {
                    "urn:ietf:params:jmap:core": {
                        "maxSizeUpload": 50000000, "maxConcurrentUpload": 4,
                        "maxSizeRequest": 10000000, "maxConcurrentRequests": 4,
                        "maxCallsInRequest": 16, "maxObjectsInGet": 500,
                        "maxObjectsInSet": 500, "collationAlgorithms": []
                    },
                    "urn:ietf:params:jmap:sieve": {},
                    "urn:ietf:params:jmap:principals": {}
                },
                "accounts": {"a": {
                    "name": "user@example.com", "isPersonal": true, "isReadOnly": false,
                    "accountCapabilities": {
                        "urn:ietf:params:jmap:sieve": {
                            "maxSizeScriptName": 512, "maxSizeScript": 65536,
                            "maxNumberScripts": 10, "maxNumberRedirects": 5,
                            "sieveExtensions": [], "notificationMethods": null,
                            "externalLists": null
                        },
                        "urn:ietf:params:jmap:principals": {}
                    }
                }},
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

fn got(list: Value, not_found: Value) -> Value {
    json!({"accountId": "a", "state": "1", "list": list, "notFound": not_found})
}

#[test]
fn a_script_read_does_not_give_an_other_script() {
    let other = json!([{"id": "s2", "name": "other", "blobId": "b2", "isActive": false}]);
    let client = client(vec![got(other, json!([]))]);

    let read = client.sieve_script_get(&Id::new("a"), &Id::new("s1"));

    assert!(matches!(read, Err(Error::Protocol(_))), "{read:?}");
}

#[test]
fn a_script_read_finds_the_asked_script_after_an_other_one() {
    let both = json!([
        {"id": "s2", "name": "other", "blobId": "b2", "isActive": false},
        {"id": "s1", "name": "mine", "blobId": "b1", "isActive": true}
    ]);
    let client = client(vec![got(both, json!([]))]);

    let read = client
        .sieve_script_get(&Id::new("a"), &Id::new("s1"))
        .unwrap();

    assert_eq!(read.map(|script| script.name), Some("mine".to_owned()));
}

#[test]
fn a_script_that_the_server_does_not_have_is_none() {
    let client = client(vec![got(json!([]), json!(["s1"]))]);

    let read = client
        .sieve_script_get(&Id::new("a"), &Id::new("s1"))
        .unwrap();

    assert_eq!(read, None);
}

#[test]
fn the_own_principal_is_not_an_object_with_an_id_that_was_not_asked_for() {
    let mine =
        json!([{"id": "p9", "type": "individual", "name": "x", "email": "user@example.com"}]);
    let client = client(vec![
        json!({"accountId": "a", "queryState": "1", "canCalculateChanges": false,
               "position": 0, "ids": ["p1"]}),
        got(mine, json!([])),
        json!({"accountId": "a", "queryState": "1", "canCalculateChanges": false,
               "position": 0, "ids": []}),
        got(json!([]), json!([])),
    ]);

    let own = client.current_user_principal_id(&Id::new("a")).unwrap();

    assert_eq!(own, None);
}
