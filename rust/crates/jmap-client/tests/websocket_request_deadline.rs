// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The WebSocket request timeout bounds the write of a request, and a cancel ends it.

#![cfg(feature = "websocket")]

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::transport::{CancelFlag, CancelScope};
use jmap_blocking::{Client, Credentials, Error, WebSocketTimeouts};
use jmap_proto::websocket::WebSocketRequest;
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
                        "maxSizeRequest": 50000000, "maxConcurrentRequests": 4,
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

/// A WebSocket endpoint that accepts the upgrade, then reads 1 KiB each 10 ms.
fn slow_reader_server(stop: &Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::clone(stop);
    thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let mut raw = stream.try_clone().unwrap();
            let _ws = accept_jmap(stream);
            let mut buf = [0u8; 1024];
            while !stop.load(Ordering::Relaxed) {
                if matches!(raw.read(&mut buf), Ok(0) | Err(_)) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    });
    format!("ws://127.0.0.1:{port}/ws")
}

#[allow(clippy::result_large_err)]
fn accept_jmap(stream: TcpStream) -> tungstenite::WebSocket<TcpStream> {
    use tungstenite::handshake::server::{ErrorResponse, Request, Response};
    tungstenite::accept_hdr(stream, |_: &Request, mut response: Response| {
        response
            .headers_mut()
            .insert("sec-websocket-protocol", "jmap".parse().unwrap());
        Ok::<_, ErrorResponse>(response)
    })
    .expect("server handshake")
}

/// A request of 4 MiB: larger than the loopback socket buffers, and the slow
/// reader takes about 40 s to read it. Keeping it at 4 MiB rather than 8 MiB
/// avoids exceeding the test time bound while encoding under ThreadSanitizer.
fn big_request() -> WebSocketRequest {
    WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .call("Core/echo", &json!({"pad": "x".repeat(4 << 20)}), "c1")
        .unwrap()
}

/// Sends `big_request` with `timeouts`, under `cancel` if given; returns the time and the result.
fn send_to_slow_reader(
    timeouts: WebSocketTimeouts,
    cancel: Option<CancelFlag>,
) -> (Duration, Result<(), Error>) {
    let stop = Arc::new(AtomicBool::new(false));
    let ws_url = slow_reader_server(&stop);
    let client = Client::connect(&session_origin(ws_url), Credentials::none()).unwrap();
    let conn = client
        .connect_websocket_with_timeouts(timeouts)
        .expect("connect");
    let request = big_request();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _scope = cancel.as_ref().map(CancelScope::install);
        let start = Instant::now();
        let result = conn.send_request(request).map(|_| ());
        let _ = tx.send((start.elapsed(), result));
        drop(conn);
    });
    let outcome = rx.recv_timeout(Duration::from_secs(20));
    stop.store(true, Ordering::Relaxed);
    outcome.expect("the request did not return in 20 s")
}

#[test]
fn a_request_to_a_peer_that_reads_slowly_ends_at_the_request_timeout() {
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(3),
        request: Duration::from_secs(2),
    };
    let (elapsed, result) = send_to_slow_reader(timeouts, None);
    assert!(
        matches!(result, Err(Error::Transport(_))),
        "a write that never ends must fail, got {result:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "the request timeout is 2 s, the request took {elapsed:?}"
    );
}

#[test]
fn a_cancel_ends_a_request_whose_write_is_slow() {
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(3),
        request: Duration::from_secs(10),
    };
    let flag = CancelFlag::new();
    let canceller = flag.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        canceller.cancel();
    });
    let (elapsed, result) = send_to_slow_reader(timeouts, Some(flag));
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "expected Error::Cancelled, got {result:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "the cancel came after 200 ms, the request took {elapsed:?}"
    );
}
