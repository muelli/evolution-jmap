// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `Mailbox/get` on a server with principals but no Mailbox sharing.
//!
//! Cyrus 3.13 has `urn:ietf:params:jmap:principals` and refuses `shareWith`
//! in `Mailbox/get` `properties` with `invalidArguments` (RFC 8620 Section 5.1).

use std::sync::{Arc, Mutex};

use jmap_blocking::transport::{HttpMethod, HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{Client, Credentials};
use jmap_proto::Id;
use jmap_proto::session::{CAPABILITY_CORE, CAPABILITY_MAIL, CAPABILITY_PRINCIPALS};
use serde_json::{Value, json};
use tracing::span::{Attributes, Id as SpanId, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// Answers like Cyrus: a `properties` list with `shareWith` gets `invalidArguments`.
#[derive(Clone, Default)]
struct CyrusLikeTransport {
    /// The `properties` argument of each `Mailbox/get` that the client sent.
    requests: Arc<Mutex<Vec<Value>>>,
}

fn session_json() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "capabilities": {
            CAPABILITY_CORE: {
                "maxSizeUpload": 50_000_000,
                "maxConcurrentUpload": 4,
                "maxSizeRequest": 10_000_000,
                "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16,
                "maxObjectsInGet": 500,
                "maxObjectsInSet": 500,
                "collationAlgorithms": []
            },
            CAPABILITY_MAIL: {},
            CAPABILITY_PRINCIPALS: {}
        },
        "accounts": {
            "acc-1": {
                "name": "alice@example.com",
                "isPersonal": true,
                "isReadOnly": false,
                "accountCapabilities": {CAPABILITY_CORE: {}, CAPABILITY_MAIL: {}, CAPABILITY_PRINCIPALS: {}}
            }
        },
        "primaryAccounts": {CAPABILITY_MAIL: "acc-1"},
        "username": "alice@example.com",
        "apiUrl": "https://jmap.example.test/jmap/",
        "downloadUrl": "https://jmap.example.test/download/{accountId}/{blobId}/{name}",
        "uploadUrl": "https://jmap.example.test/upload/{accountId}/",
        "eventSourceUrl": "https://jmap.example.test/eventsource/",
        "state": "1"
    }))
    .unwrap()
}

impl Transport for CyrusLikeTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body = if request.method == HttpMethod::Get {
            session_json()
        } else {
            let parsed: Value = serde_json::from_slice(request.body.unwrap_or(b"{}")).unwrap();
            let call = &parsed["methodCalls"][0];
            assert_eq!(call[0], "Mailbox/get", "unexpected call {call}");
            let properties = call[1]["properties"].clone();
            self.requests.lock().unwrap().push(properties.clone());
            let refused = properties
                .as_array()
                .and_then(|list| list.iter().position(|p| p == "shareWith"));
            let answer = match refused {
                Some(index) => json!(["error", {
                    "type": "invalidArguments",
                    "arguments": [format!("properties[{index}:shareWith]")]
                }, call[2]]),
                None => json!(["Mailbox/get", {
                    "accountId": "acc-1",
                    "state": "15",
                    "list": [{"id": "inbox-1", "name": "Inbox", "role": "inbox"}],
                    "notFound": []
                }, call[2]]),
            };
            serde_json::to_vec(&json!({"sessionState": "1", "methodResponses": [answer]})).unwrap()
        };
        Ok(HttpResponse {
            status: 200,
            content_type: Some("application/json".to_owned()),
            body,
            final_url: request.url.to_owned(),
        })
    }
}

/// Records the level of each event.
struct LevelRecorder(Arc<Mutex<Vec<Level>>>);

impl Subscriber for LevelRecorder {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &Attributes<'_>) -> SpanId {
        SpanId::from_u64(1)
    }
    fn record(&self, _span: &SpanId, _values: &Record<'_>) {}
    fn record_follows_from(&self, _span: &SpanId, _follows: &SpanId) {}
    fn event(&self, event: &Event<'_>) {
        self.0.lock().unwrap().push(*event.metadata().level());
    }
    fn enter(&self, _span: &SpanId) {}
    fn exit(&self, _span: &SpanId) {}
}

fn connect(transport: &CyrusLikeTransport) -> Client {
    Client::builder()
        .transport(transport.clone())
        .connect("https://jmap.example.test", Credentials::none())
        .expect("the stub session must connect")
}

fn asked_for_share_with(properties: &Value) -> bool {
    properties
        .as_array()
        .is_some_and(|list| list.iter().any(|p| p == "shareWith"))
}

#[test]
fn a_server_that_refuses_mailbox_share_with_still_lists_the_mailboxes() {
    let transport = CyrusLikeTransport::default();
    let client = connect(&transport);
    let levels = Arc::new(Mutex::new(Vec::new()));

    let result = tracing::subscriber::with_default(LevelRecorder(levels.clone()), || {
        client.mailbox_get(&Id::from("acc-1"))
    });

    let response = result.expect("Mailbox/get must succeed without shareWith");
    assert_eq!(response.list.len(), 1, "the Inbox must be in the list");
    let levels = levels.lock().unwrap();
    assert!(
        !levels
            .iter()
            .any(|l| *l == Level::WARN || *l == Level::ERROR),
        "an expected refusal of shareWith must not log a WARN or ERROR: {levels:?}"
    );
}

#[test]
fn a_refused_share_with_is_not_asked_for_again_in_the_session() {
    let transport = CyrusLikeTransport::default();
    let client = connect(&transport);
    let account = Id::from("acc-1");

    client.mailbox_get(&account).expect("first Mailbox/get");
    let before = transport.requests.lock().unwrap().len();
    client.mailbox_get(&account).expect("second Mailbox/get");

    let requests = transport.requests.lock().unwrap();
    let later = &requests[before..];
    assert_eq!(
        later.len(),
        1,
        "the second fetch must be one request: {later:?}"
    );
    assert!(
        !asked_for_share_with(&later[0]),
        "the second fetch must not ask for shareWith again: {later:?}"
    );
}

#[test]
fn the_client_tells_whether_the_server_refused_mailbox_share_with() {
    let transport = CyrusLikeTransport::default();
    let client = connect(&transport);
    assert!(!client.mailbox_share_with_refused());

    client.mailbox_get(&Id::from("acc-1")).expect("Mailbox/get");

    assert!(client.mailbox_share_with_refused());
}
