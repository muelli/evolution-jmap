// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A flood of small WebSocket frames does not keep a request from being sent.

#![cfg(feature = "websocket")]

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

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

/// A WebSocket endpoint that reads the first request, answers nothing and then
/// sends text frames of 2 bytes as fast as it can until `stop`.
fn flood_server(stop: &Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::clone(stop);
    thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let mut raw = stream.try_clone().unwrap();
            let mut ws = accept_jmap(stream);
            let _ = ws.read();
            // Unmasked text frames: `{}` is not a JMAP message.
            let frames: Vec<u8> = [0x81u8, 0x02, b'{', b'}'].repeat(16 * 1024);
            while !stop.load(Ordering::Relaxed) {
                if raw.write_all(&frames).is_err() {
                    break;
                }
            }
        }
    });
    format!("ws://127.0.0.1:{port}/ws")
}

/// A WebSocket endpoint that answers the first request after 1,000 frames of
/// 2 bytes, all in one write, and then sends nothing until `stop`.
fn burst_then_answer_server(stop: &Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::clone(stop);
    thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let mut raw = stream.try_clone().unwrap();
            let mut ws = accept_jmap(stream);
            let _ = ws.read();
            let answer = json!({
                "@type": "Response",
                "requestId": "r1",
                "methodResponses": [["Core/echo", {}, "one"]],
                "sessionState": "s1"
            })
            .to_string();
            let mut bytes = [0x81u8, 0x02, b'{', b'}'].repeat(1000);
            bytes.extend_from_slice(&[0x81, answer.len() as u8]);
            bytes.extend_from_slice(answer.as_bytes());
            let _ = raw.write_all(&bytes);
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(20));
            }
        }
    });
    format!("ws://127.0.0.1:{port}/ws")
}

fn echo(call_id: &str) -> WebSocketRequest {
    WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .call("Core/echo", &json!({"n": call_id}), call_id)
        .unwrap()
}

#[test]
fn a_request_during_a_frame_flood_ends_at_the_request_timeout() {
    let stop = Arc::new(AtomicBool::new(false));
    let client =
        Client::connect(&session_origin(flood_server(&stop)), Credentials::none()).unwrap();
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(3),
        request: Duration::from_millis(500),
    };
    let conn = client
        .connect_websocket_with_timeouts(timeouts)
        .expect("connect");
    // The server floods after it has read this one.
    let _ = conn.send_request(echo("one"));
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let start = Instant::now();
        let result = conn.send_request(echo("two")).map(|_| ());
        let _ = tx.send((start.elapsed(), result));
        drop(conn);
    });
    let outcome = rx.recv_timeout(Duration::from_secs(20));
    stop.store(true, Ordering::Relaxed);
    let (elapsed, result) = outcome.expect("the request did not return in 20 s");
    assert!(
        matches!(result, Err(Error::Transport(_))),
        "a request with no answer must time out, got {result:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "the request timeout is 500 ms, the request took {elapsed:?}"
    );
}

#[test]
fn an_answer_behind_a_burst_of_frames_arrives() {
    let stop = Arc::new(AtomicBool::new(false));
    let origin = session_origin(burst_then_answer_server(&stop));
    let client = Client::connect(&origin, Credentials::none()).unwrap();
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(3),
        request: Duration::from_secs(3),
    };
    let conn = client
        .connect_websocket_with_timeouts(timeouts)
        .expect("connect");
    let result = conn.send_request(echo("one").with_id("r1"));
    stop.store(true, Ordering::Relaxed);
    let response = result.expect("the answer after the burst must arrive");
    assert_eq!(response.method_responses.len(), 1);
}
