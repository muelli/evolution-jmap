// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A push endpoint on another origin than the session gets no credentials.
//!
//! The API, upload and download calls already follow this rule.

#![cfg(feature = "websocket")]

mod common;

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use jmap_blocking::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{Client, Credentials, EventSourceTimeouts, WebSocketPushTimeouts};
use serde_json::json;
use tungstenite::handshake::server::{Callback, ErrorResponse, Request, Response};

const WAIT: Duration = Duration::from_secs(10);
const SESSION_ORIGIN: &str = "https://mail.example.org";

/// Serves only the session document; the push endpoints are real sockets.
struct SessionOnly {
    session: Vec<u8>,
}

impl Transport for SessionOnly {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        Ok(HttpResponse {
            status: 200,
            content_type: Some("application/json".into()),
            body: self.session.clone(),
            final_url: request.url.to_string(),
        })
    }
}

fn session(event_source_url: &str, websocket_url: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "capabilities": {
            "urn:ietf:params:jmap:core": {
                "maxSizeUpload": 50000000, "maxConcurrentUpload": 4,
                "maxConcurrentRequests": 4, "maxObjectsInGet": 500,
                "maxObjectsInSet": 500, "maxSizeRequest": 10000000,
                "maxCallsInRequest": 16, "collationAlgorithms": []
            },
            "urn:ietf:params:jmap:websocket": {"url": websocket_url, "supportsPush": true}
        },
        "accounts": {}, "primaryAccounts": {}, "username": "u",
        "apiUrl": format!("{SESSION_ORIGIN}/api"),
        "downloadUrl": format!("{SESSION_ORIGIN}/download/{{accountId}}/{{blobId}}/{{name}}?type={{type}}"),
        "uploadUrl": format!("{SESSION_ORIGIN}/upload/{{accountId}}"),
        "eventSourceUrl": event_source_url,
        "state": "s1"
    }))
    .unwrap()
}

fn client(event_source_url: &str, websocket_url: &str) -> Client {
    Client::builder()
        .transport(SessionOnly {
            session: session(event_source_url, websocket_url),
        })
        .connect(SESSION_ORIGIN, Credentials::basic("user", "secret"))
        .expect("the session document is accepted")
}

/// Reads the head of one HTTP request and sends whether it had an `Authorization` line.
fn event_source_listener() -> (String, mpsc::Receiver<bool>, common::BoundedThread<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/events?types={{types}}&closeafter=no&ping=0",
        listener.local_addr().unwrap().port()
    );
    let (tx, rx) = mpsc::channel();
    let stop = common::stop_flag();
    let thread = common::BoundedThread::spawn("push-credentials-es", move || {
        let Some(stream) = common::accept_bounded(&listener, &stop, WAIT) else {
            return;
        };
        let mut authorized = false;
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            if line.is_empty() {
                break;
            }
            authorized |= line.to_ascii_lowercase().starts_with("authorization:");
        }
        let _ = tx.send(authorized);
    });
    (url, rx, thread)
}

struct Capture(mpsc::Sender<bool>);

impl Callback for Capture {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        let _ = self.0.send(request.headers().contains_key("authorization"));
        let mut response = response;
        response.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            tungstenite::http::HeaderValue::from_static("jmap"),
        );
        Ok(response)
    }
}

/// Accepts one WebSocket handshake and sends whether it had an `Authorization` header.
fn websocket_listener() -> (String, mpsc::Receiver<bool>, common::BoundedThread<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "ws://127.0.0.1:{}/ws",
        listener.local_addr().unwrap().port()
    );
    let (tx, rx) = mpsc::channel();
    let stop = common::stop_flag();
    let thread = common::BoundedThread::spawn("push-credentials-ws", move || {
        let Some(stream) = common::accept_bounded(&listener, &stop, WAIT) else {
            return;
        };
        if let Ok(mut ws) = tungstenite::accept_hdr(stream, Capture(tx)) {
            let _ = ws.close(None);
            let _ = ws.flush();
        }
    });
    (url, rx, thread)
}

#[test]
fn an_event_source_on_another_origin_gets_no_credentials() {
    let (url, authorized, thread) = event_source_listener();
    let client = client(&url, "wss://mail.example.org/ws");
    let mut push = client
        .event_source_with_timeouts(&["*"], EventSourceTimeouts::default())
        .expect("an event source");
    let sent = authorized
        .recv_timeout(WAIT)
        .expect("the event source connects");
    push.stop();
    thread.finish_within(WAIT);
    assert!(!sent, "the credentials went to {url}");
}

#[test]
fn a_websocket_on_another_origin_gets_no_credentials() {
    let (url, authorized, thread) = websocket_listener();
    let client = client(&format!("{SESSION_ORIGIN}/events"), &url);
    let _ = client.connect_websocket();
    let sent = authorized
        .recv_timeout(WAIT)
        .expect("the websocket connects");
    thread.finish_within(WAIT);
    assert!(!sent, "the credentials went to {url}");
}

#[test]
fn a_websocket_push_on_another_origin_gets_no_credentials() {
    let (url, authorized, thread) = websocket_listener();
    let client = client(&format!("{SESSION_ORIGIN}/events"), &url);
    let push = jmap_blocking::WebSocketPushSubscription::start(
        &client,
        &["*"],
        WebSocketPushTimeouts::default(),
    );
    let sent = authorized
        .recv_timeout(WAIT)
        .expect("the websocket connects");
    drop(push);
    thread.finish_within(WAIT);
    assert!(!sent, "the credentials went to {url}");
}
