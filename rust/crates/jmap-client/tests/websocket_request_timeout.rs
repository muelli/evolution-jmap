// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The timeout of one WebSocket request fails only that request.

#![cfg(feature = "websocket")]

use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::{Client, Credentials, WebSocketTimeouts, WebSocketTransportConfig};
use jmap_proto::request::Request;
use serde_json::{Value, json};

const CORE: &str = "urn:ietf:params:jmap:core";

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

/// Never answers the call `slow`; answers each other call `answer_after` after it came.
fn one_slow_call_server(answer_after: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut ws = accept_jmap(stream);
        while let Ok(message) = ws.read() {
            let tungstenite::Message::Text(text) = message else {
                continue;
            };
            let frame: Value = serde_json::from_str(&text).unwrap();
            let call = frame["methodCalls"][0].clone();
            if call[2] == "slow" {
                continue;
            }
            thread::sleep(answer_after);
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
    format!("ws://127.0.0.1:{port}/ws")
}

fn set_call(call_id: &str) -> Request {
    Request::new([CORE])
        .call("Foo/set", &json!({"accountId": "a"}), call_id)
        .unwrap()
}

#[test]
fn a_timed_out_request_leaves_the_other_requests_on_the_socket() {
    let request_timeout = Duration::from_millis(400);
    let client = Client::builder()
        .use_websocket(true)
        .websocket_config(WebSocketTransportConfig {
            timeouts: WebSocketTimeouts {
                connect: Duration::from_secs(5),
                request: request_timeout,
            },
            ..WebSocketTransportConfig::default()
        })
        .connect(
            &session_origin(one_slow_call_server(Duration::from_millis(300))),
            Credentials::none(),
        )
        .unwrap();
    let client = std::sync::Arc::new(client);

    let slow_client = std::sync::Arc::clone(&client);
    let start = Instant::now();
    let slow = thread::spawn(move || slow_client.api_call(&set_call("slow")));
    thread::sleep(Duration::from_millis(250));
    // The answer comes at about 550 ms, after the slow request timed out at 400 ms.
    let fast = client.api_call(&set_call("fast"));
    let slow = slow.join().unwrap();
    assert!(slow.is_err(), "the unanswered request must time out");
    assert!(
        start.elapsed() > request_timeout,
        "the second answer came before the first request timed out; the test proves nothing"
    );
    let fast = fast.expect("one timed out request failed another request on the socket");
    assert_eq!(fast.method_responses[0].call_id, "fast");

    let next = client
        .api_call(&set_call("next"))
        .expect("the socket must stay usable after a timeout");
    assert_eq!(next.method_responses[0].call_id, "next");
}
