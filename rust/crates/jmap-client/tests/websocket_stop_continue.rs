// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A stop and continue of the process keeps the WebSocket connection.
//! Its own test binary: the test stops the whole process.

#![cfg(all(feature = "websocket", target_os = "linux"))]

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use jmap_blocking::{Client, Credentials};
use jmap_proto::request::Request;
use serde_json::{Value, json};

const CORE: &str = "urn:ietf:params:jmap:core";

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
                "primaryAccounts": {CORE: "a"},
                "capabilities": {
                    CORE: {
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

/// Answers each call on each connection and counts the connections.
fn echo_server(connections: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                continue;
            };
            connections.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || {
                let mut ws = accept_jmap(stream);
                while let Ok(message) = ws.read() {
                    let tungstenite::Message::Text(text) = message else {
                        continue;
                    };
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    let call = frame["methodCalls"][0].clone();
                    let answer = json!({
                        "@type": "Response",
                        "requestId": frame["id"],
                        "methodResponses": [[call[0], {"accountId": "a"}, call[2]]],
                        "sessionState": "s1"
                    });
                    if ws
                        .send(tungstenite::Message::text(answer.to_string()))
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    format!("ws://127.0.0.1:{port}/ws")
}

fn set_call(call_id: &str) -> Request {
    Request::new([CORE])
        .call("Foo/set", &json!({"accountId": "a"}), call_id)
        .unwrap()
}

/// Stops this process with SIGSTOP; a child process continues it.
fn stop_and_continue() {
    let pid = std::process::id();
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("kill -STOP {pid}; sleep 0.2; kill -CONT {pid}"))
        .status()
        .expect("run sh");
    assert!(status.success());
}

#[test]
fn a_stop_and_continue_keeps_the_websocket_connection() {
    let connections = Arc::new(AtomicUsize::new(0));
    let client = Client::builder()
        .use_websocket(true)
        .connect(
            &session_origin(echo_server(Arc::clone(&connections))),
            Credentials::none(),
        )
        .unwrap();
    client.api_call(&set_call("first")).expect("first call");
    assert_eq!(connections.load(Ordering::SeqCst), 1);

    // The reader waits in a 20 ms peek; a stop then gives it EINTR (signal(7)).
    for _ in 0..3 {
        stop_and_continue();
        thread::sleep(Duration::from_millis(100));
    }

    let next = client
        .api_call(&set_call("next"))
        .expect("call after continue");
    assert_eq!(next.method_responses[0].call_id, "next");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "the WebSocket connection was dropped after a stop and continue"
    );
}
