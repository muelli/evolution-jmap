// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The WebSocket connect timeout bounds the whole handshake, and a cancel ends it.

#![cfg(feature = "websocket")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::transport::{CancelFlag, CancelScope};
use jmap_blocking::{
    Client, Credentials, Error, WebSocketPushTimeouts, WebSocketTimeouts, WebSocketTransportConfig,
};
use serde_json::json;

/// Serves a session that names `ws_url` until the test process ends.
fn session_origin(ws_url: String) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", server.server_addr());
    let o = origin.clone();
    thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let session = json!({
                "username": "t@example.com",
                "apiUrl": format!("{o}/api"),
                "downloadUrl": format!("{o}/d/{{accountId}}/{{blobId}}/{{name}}"),
                "uploadUrl": format!("{o}/u/{{accountId}}"),
                "eventSourceUrl": format!("{o}/es/"),
                "state": "s1",
                "accounts": {"a": {"name": "t", "isPersonal": true, "isReadOnly": false,
                    "accountCapabilities": {}}},
                "primaryAccounts": {"urn:ietf:params:jmap:core": "a"},
                "capabilities": {
                    "urn:ietf:params:jmap:core": {
                        "maxSizeUpload": 50000000, "maxConcurrentUpload": 4,
                        "maxSizeRequest": 10000000, "maxConcurrentRequests": 4,
                        "maxCallsInRequest": 16, "maxObjectsInGet": 500,
                        "maxObjectsInSet": 500, "collationAlgorithms": []
                    },
                    "urn:ietf:params:jmap:websocket": {"url": ws_url, "supportsPush": true}
                }
            });
            let header =
                tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                    .unwrap();
            let _ = request.respond(
                tiny_http::Response::from_data(serde_json::to_vec(&session).unwrap())
                    .with_header(header),
            );
        }
    });
    origin
}

/// A WebSocket endpoint that sends each upgrade answer one byte each 100 ms.
fn dripping_upgrade_server(stop: &Arc<AtomicBool>) -> String {
    dripping_upgrade_server_counted(stop, Arc::new(AtomicUsize::new(0)))
}

/// As [`dripping_upgrade_server`], and counts the connections in `accepts`.
fn dripping_upgrade_server_counted(stop: &Arc<AtomicBool>, accepts: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::clone(stop);
    thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            accepts.fetch_add(1, Ordering::SeqCst);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nX-Pad: ");
                while !stop.load(Ordering::Relaxed) {
                    if stream.write_all(b"a").is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            });
        }
    });
    format!("ws://127.0.0.1:{port}/ws")
}

#[test]
fn a_dripped_upgrade_answer_ends_at_the_connect_timeout() {
    let stop = Arc::new(AtomicBool::new(false));
    let ws_url = dripping_upgrade_server(&stop);
    let client = Client::connect(&session_origin(ws_url), Credentials::none()).unwrap();
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_millis(300),
        request: Duration::from_millis(300),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let start = Instant::now();
        let result = client.connect_websocket_with_timeouts(timeouts).map(|_| ());
        let _ = tx.send((start.elapsed(), result));
    });
    let outcome = rx.recv_timeout(Duration::from_secs(20));
    stop.store(true, Ordering::Relaxed);
    let (elapsed, result) = outcome.expect("the connect did not return in 20 s");
    assert!(
        matches!(result, Err(Error::Transport(_))),
        "a handshake that never ends must fail, got {result:?}"
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "the connect timeout is 300 ms, the connect took {elapsed:?}"
    );
}

#[test]
fn a_cancel_ends_a_request_that_waits_for_the_upgrade() {
    let stop = Arc::new(AtomicBool::new(false));
    let ws_url = dripping_upgrade_server(&stop);
    let client = Client::builder()
        .use_websocket(true)
        .websocket_config(WebSocketTransportConfig {
            timeouts: WebSocketTimeouts {
                connect: Duration::from_secs(10),
                request: Duration::from_secs(10),
            },
            ..WebSocketTransportConfig::default()
        })
        .connect(&session_origin(ws_url), Credentials::none())
        .unwrap();
    let flag = CancelFlag::new();
    let canceller = flag.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        canceller.cancel();
    });
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _scope = CancelScope::install(&flag);
        let start = Instant::now();
        let result = client.echo(json!({}));
        let _ = tx.send((start.elapsed(), result));
    });
    let outcome = rx.recv_timeout(Duration::from_secs(20));
    stop.store(true, Ordering::Relaxed);
    let (elapsed, result) = outcome.expect("the request did not return in 20 s");
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "expected Error::Cancelled, got {result:?}"
    );
    assert!(
        elapsed < Duration::from_millis(1000),
        "the cancel came after 200 ms, the request took {elapsed:?}"
    );
}

#[test]
fn a_push_stream_gives_up_a_dripped_upgrade_at_the_connect_timeout() {
    let stop = Arc::new(AtomicBool::new(false));
    let accepts = Arc::new(AtomicUsize::new(0));
    let ws_url = dripping_upgrade_server_counted(&stop, Arc::clone(&accepts));
    let client = Client::connect(&session_origin(ws_url), Credentials::none()).unwrap();
    let timeouts = WebSocketPushTimeouts {
        connect: Duration::from_millis(300),
        initial_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(100),
        ..WebSocketPushTimeouts::default()
    };
    let mut subscription = client.websocket_push_with_timeouts(&[], timeouts).unwrap();
    thread::sleep(Duration::from_millis(2500));
    let seen = accepts.load(Ordering::SeqCst);
    subscription.stop();
    stop.store(true, Ordering::Relaxed);
    assert!(
        seen >= 3,
        "each try must end at the 300 ms connect timeout; {seen} tries in 2.5 s"
    );
}
