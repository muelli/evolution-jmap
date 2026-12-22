// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Memory tests for JMAP response unwrapping in `jmap-client`.
//!
//! `single_call_inner` and `unwrap_invocation` should move the matched
//! `Invocation` out of `Response::method_responses` instead of deep-cloning
//! `invocation.arguments`. Deep-cloning a large `Email/get` response leaves
//! temporary `serde_json::Value` blocks beside live rows and causes heap
//! fragmentation.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;

use jmap_blocking::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{Client, Credentials};
use jmap_proto::Id;
use jmap_proto::mail::{Email, EmailQueryFilter};
use jmap_proto::request::Invocation;
use jmap_proto::session::CAPABILITY_CORE;
use serde_json::{Map, Value, json};

struct Counting;

thread_local! {
    static BLOCKS: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static MADE: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: every call delegates directly to `System`; counters are thread-local side effects.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = BLOCKS.with(|blocks| {
            blocks.set(blocks.get() + 1);
            blocks.get()
        });
        PEAK.with(|peak| peak.set(peak.get().max(now)));
        MADE.with(|made| made.set(made.get() + 1));
        // SAFETY: caller provides a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        BLOCKS.with(|blocks| blocks.set(blocks.get() - 1));
        // SAFETY: caller provides a live allocation matching layout.
        unsafe { System.dealloc(block, layout) }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        MADE.with(|made| made.set(made.get() + 1));
        // SAFETY: caller provides a live allocation matching layout.
        unsafe { System.realloc(block, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn blocks() -> isize {
    BLOCKS.with(Cell::get)
}

fn reset_peak() {
    PEAK.with(|peak| peak.set(blocks()));
}

fn peak() -> isize {
    PEAK.with(Cell::get)
}

fn made() -> usize {
    MADE.with(Cell::get)
}

struct SequenceTransport {
    responses: Mutex<Vec<Vec<u8>>>,
}

impl SequenceTransport {
    fn new(responses: Vec<Vec<u8>>) -> Self {
        let mut reversed = responses;
        reversed.reverse();
        Self {
            responses: Mutex::new(reversed),
        }
    }
}

impl Transport for SequenceTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body = self
            .responses
            .lock()
            .unwrap()
            .pop()
            .expect("queued mock HTTP response");
        Ok(HttpResponse {
            status: 200,
            content_type: Some("application/json".into()),
            body,
            final_url: request.url.to_owned(),
        })
    }
}

fn session_json() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "capabilities": {
            "urn:ietf:params:jmap:core": {
                "maxSizeUpload": 50_000_000,
                "maxConcurrentUpload": 4,
                "maxSizeRequest": 10_000_000,
                "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16,
                "maxObjectsInGet": 500,
                "maxObjectsInSet": 500,
                "collationAlgorithms": ["i;ascii-casemap", "i;octet"]
            },
            "urn:ietf:params:jmap:mail": {},
            "urn:ietf:params:jmap:submission": {}
        },
        "accounts": {
            "a1": {
                "name": "user@example.com",
                "isPersonal": true,
                "isReadOnly": false,
                "accountCapabilities": {
                    "urn:ietf:params:jmap:mail": {},
                    "urn:ietf:params:jmap:submission": {}
                }
            }
        },
        "primaryAccounts": {
            "urn:ietf:params:jmap:mail": "a1",
            "urn:ietf:params:jmap:submission": "a1"
        },
        "username": "user@example.com",
        "apiUrl": "http://127.0.0.1:8080/api",
        "downloadUrl": "http://127.0.0.1:8080/download/{accountId}/{blobId}/{name}?type={type}",
        "uploadUrl": "http://127.0.0.1:8080/upload/{accountId}/",
        "eventSourceUrl": "http://127.0.0.1:8080/events",
        "state": "s1"
    }))
    .unwrap()
}

/// `single_call` must move `invocation.arguments` out of the parsed `Response`
/// rather than deep-cloning the entire JSON value tree.
#[test]
fn single_call_moves_response_arguments_without_cloning() {
    const ITEMS: usize = 250;
    let mut entries = Map::new();
    for i in 0..ITEMS {
        entries.insert(
            format!("item-{i:04}"),
            json!({
                "id": format!("M{i:04}"),
                "subject": format!("Subject line number {i:04}"),
                "preview": format!("Preview text for message {i:04} with enough content."),
                "from": format!("sender-{i:04}@example.com"),
                "to": format!("recipient-{i:04}@example.com"),
            }),
        );
    }
    let response_body = serde_json::to_vec(&json!({
        "methodResponses": [
            ["Core/echo", Value::Object(entries), "c0"]
        ],
        "sessionState": "s1"
    }))
    .unwrap();

    let client = Client::builder()
        .transport(SequenceTransport::new(vec![session_json(), response_body]))
        .connect("http://127.0.0.1:8080", Credentials::none())
        .unwrap();

    reset_peak();
    let before = blocks();
    let value = client
        .single_call(&[CAPABILITY_CORE], "Core/echo", &json!({}))
        .unwrap();
    let kept = blocks() - before;
    let extra = peak() - before - kept;

    assert_eq!(value.as_object().unwrap().len(), ITEMS);
    assert!(
        kept > 1000,
        "expected a substantial JSON payload, got only {kept} live blocks"
    );
    // Cloning `invocation.arguments` holds both the original and cloned JSON
    // trees at the same time (`extra >= kept`). Moving it out leaves only the
    // small request/envelope overhead.
    assert!(
        extra < kept / 4,
        "single_call held {extra} extra live blocks above the {kept} blocks of its result"
    );
}

/// `email_query_then_get` must move the `Email/get` invocation out of the
/// response instead of cloning its JSON tree in `unwrap_invocation`.
#[test]
fn email_query_then_get_does_not_clone_response_arguments() {
    const ITEMS: usize = 200;
    let ids: Vec<String> = (0..ITEMS).map(|i| format!("M{i:04}")).collect();
    let list: Vec<Value> = (0..ITEMS)
        .map(|i| {
            json!({
                "id": format!("M{i:04}"),
                "blobId": format!("B{i:04}"),
                "threadId": format!("T{i:04}"),
                "mailboxIds": { "inbox": true },
                "keywords": { "$seen": true },
                "size": 1024,
                "receivedAt": "2026-01-15T10:00:00Z",
                "sentAt": "2026-01-15T09:55:00Z",
                "subject": format!("Subject line number {i:04}"),
                "preview": format!("Preview text for message {i:04}."),
                "from": [{ "name": format!("Sender {i:04}"), "email": format!("s{i}@example.com") }],
                "to": [{ "name": format!("Recipient {i:04}"), "email": format!("r{i}@example.com") }],
                "messageId": [format!("m{i}@example.com")],
                "references": [format!("ref{i}@example.com")]
            })
        })
        .collect();

    let response_body = serde_json::to_vec(&json!({
        "methodResponses": [
            ["Email/query", {
                "accountId": "a1",
                "queryState": "q1",
                "canCalculateChanges": false,
                "position": 0,
                "ids": ids
            }, "c0"],
            ["Email/get", {
                "accountId": "a1",
                "state": "e1",
                "list": list,
                "notFound": []
            }, "c1"]
        ],
        "sessionState": "s1"
    }))
    .unwrap();

    let client = Client::builder()
        .transport(SequenceTransport::new(vec![session_json(), response_body]))
        .connect("http://127.0.0.1:8080", Credentials::none())
        .unwrap();

    let account_id = Id::new("a1");
    reset_peak();
    let before = blocks();
    let made_before = made();
    let emails = client
        .email_query_then_get(&account_id, EmailQueryFilter::default(), None, None)
        .unwrap();
    let kept = blocks() - before;
    let extra = peak() - before - kept;
    let made_total = made() - made_before;

    assert_eq!(emails.len(), ITEMS);
    assert!(
        kept > 1000,
        "expected a substantial Email list, got only {kept} live blocks"
    );
    // Without cloning `Email/get` arguments, `serde_json::from_value` consumes
    // the parsed JSON tree directly. With a clone, both copies live together
    // alongside the deserialized `Email` structs (`extra` is roughly twice as large).
    assert!(
        extra < kept + 8 * (ITEMS as isize),
        "email_query_then_get held {extra} extra live blocks above {kept} kept blocks \
         ({made_total} total allocations)"
    );
}

/// `Client::unwrap_invocation` moves `invocation.arguments` with zero heap
/// allocations.
#[test]
fn unwrap_invocation_moves_arguments_without_allocating() {
    let mut entries = Map::new();
    for i in 0..200 {
        entries.insert(
            format!("k{i:04}"),
            json!({
                "id": format!("M{i:04}"),
                "subject": format!("Subject {i:04}"),
                "preview": format!("Preview {i:04}")
            }),
        );
    }
    let invocation = Invocation::from_value("Email/get", Value::Object(entries), "c0");

    let made_before = made();
    let value = Client::unwrap_invocation(invocation, "Email/get").unwrap();
    let made_during = made() - made_before;

    assert_eq!(value.as_object().unwrap().len(), 200);
    assert_eq!(
        made_during, 0,
        "unwrap_invocation allocated {made_during} blocks instead of moving arguments"
    );
}

/// Removing an earlier call's response must preserve the relative order of
/// remaining responses sharing a later call id (such as Cyrus's extra
/// `Email/set` emitted alongside `EmailSubmission/set`).
#[test]
fn send_email_keeps_submission_response_order_with_cyrus_extra_email_set() {
    let response_body = serde_json::to_vec(&json!({
        "methodResponses": [
            ["Email/set", {
                "accountId": "a1",
                "oldState": "e1",
                "newState": "e2",
                "created": {
                    "draft": {
                        "id": "M1",
                        "blobId": "B1",
                        "threadId": "T1",
                        "size": 42
                    }
                }
            }, "c0"],
            ["EmailSubmission/set", {
                "accountId": "a1",
                "oldState": "sub1",
                "newState": "sub2",
                "created": {
                    "submission": {
                        "id": "S1",
                        "identityId": "I1",
                        "emailId": "M1",
                        "threadId": "T1",
                        "sendAt": "2026-01-15T10:00:00Z",
                        "undoStatus": "final"
                    }
                }
            }, "c1"],
            ["Email/set", {
                "accountId": "a1",
                "oldState": "e2",
                "newState": "e3",
                "updated": {
                    "M1": null
                }
            }, "c1"]
        ],
        "sessionState": "s1"
    }))
    .unwrap();

    let client = Client::builder()
        .transport(SequenceTransport::new(vec![session_json(), response_body]))
        .connect("http://127.0.0.1:8080", Credentials::none())
        .unwrap();

    let account_id = Id::new("a1");
    let identity_id = Id::new("I1");
    let mut draft = Email::default();
    draft.subject = Some("Hello".to_owned());

    let (created_email, submission) = client
        .send_email(
            &account_id,
            &draft,
            &identity_id,
            Some(json!({ "mailboxIds": { "sent": true } })),
        )
        .unwrap();

    assert_eq!(created_email.id.as_ref().map(Id::as_str), Some("M1"));
    assert_eq!(submission.id.as_ref().map(Id::as_str), Some("S1"));
}
