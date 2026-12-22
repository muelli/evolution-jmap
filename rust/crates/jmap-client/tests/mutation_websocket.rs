// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mutation test coverage suite for jmap-client/src/websocket.rs.
//!
//! Verifies RFC 8887 WebSocket transport, push subscriptions, URL parsing,
//! frame size limits, Host header formatting including IPv6 bracket handling,
//! InboundFrameAction parsing, and close handshake outcomes.

#![cfg(feature = "websocket")]
#![allow(clippy::result_large_err)]

mod common;

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use jmap_blocking::transport::{CancelFlag, CancelScope};
use jmap_blocking::websocket::{
    CloseHandshakeOutcome, DEFAULT_CONNECT_TIMEOUT, DEFAULT_MAX_FRAME_SIZE,
    DEFAULT_MAX_MESSAGE_SIZE, DEFAULT_REQUEST_TIMEOUT, InboundFrameAction, WebSocketConnection,
    WebSocketLimits, WebSocketPushItem, WebSocketPushSubscription, WebSocketPushTimeouts,
    WebSocketTimeouts, parse_inbound_message, parse_inbound_text, parse_websocket_url,
    rebase_websocket_url, to_http_equivalent_url, tungstenite,
};
use jmap_blocking::{Client, Credentials, Error};
use serde_json::json;

struct TestHttpServer {
    origin: String,
    running: Arc<AtomicBool>,
    handle: Option<common::BoundedThread<()>>,
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.finish_within(Duration::from_secs(5));
        }
    }
}

fn start_session_server(ws_url: String, supports_push: bool) -> TestHttpServer {
    let server =
        Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind session http server"));
    let origin = format!("http://{}", server.server_addr());
    let running = Arc::new(AtomicBool::new(true));

    let s_server = Arc::clone(&server);
    let s_running = Arc::clone(&running);
    let s_ws_url = ws_url;
    let s_origin = origin.clone();

    let handle = common::BoundedThread::spawn("ws-session-http", move || {
        while s_running.load(Ordering::Relaxed) {
            let request = match s_server.recv_timeout(Duration::from_millis(50)) {
                Ok(Some(req)) => req,
                Ok(None) => continue,
                Err(_) => break,
            };

            let capabilities = json!({
                "urn:ietf:params:jmap:core": {
                    "maxSizeUpload": 50000000,
                    "maxConcurrentUpload": 4,
                    "maxSizeRequest": 10000000,
                    "maxConcurrentRequests": 4,
                    "maxCallsInRequest": 16,
                    "maxObjectsInGet": 500,
                    "maxObjectsInSet": 500,
                    "collationAlgorithms": ["i;ascii-numeric", "i;ascii-casemap", "i;unicode-casemap"]
                },
                "urn:ietf:params:jmap:websocket": {
                    "url": s_ws_url,
                    "supportsPush": supports_push
                }
            });

            let session = json!({
                "username": "tester@example.com",
                "apiUrl": format!("{s_origin}/api"),
                "downloadUrl": format!("{s_origin}/download/{{blobId}}"),
                "uploadUrl": format!("{s_origin}/upload"),
                "eventSourceUrl": format!("{s_origin}/eventsource"),
                "state": "s1",
                "accounts": {
                    "acc1": {
                        "name": "tester@example.com",
                        "isPersonal": true,
                        "isReadOnly": false,
                        "accountCapabilities": {}
                    }
                },
                "primaryAccounts": {
                    "urn:ietf:params:jmap:core": "acc1"
                },
                "capabilities": capabilities
            });

            let body = serde_json::to_vec(&session).unwrap();
            let response = tiny_http::Response::new(
                tiny_http::StatusCode(200),
                vec![
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap(),
                ],
                std::io::Cursor::new(body),
                None,
                None,
            );
            let _ = request.respond(response);
        }
    });

    TestHttpServer {
        origin,
        running,
        handle: Some(handle),
    }
}

fn client_for_session(origin: &str) -> Client {
    Client::builder()
        .connect(origin, Credentials::bearer("test-token"))
        .expect("build client")
}

#[test]
fn websocket_limits_and_timeouts_traits_verification() {
    assert_eq!(DEFAULT_CONNECT_TIMEOUT, Duration::from_secs(30));
    assert_eq!(DEFAULT_REQUEST_TIMEOUT, Duration::from_secs(30));
    assert_eq!(DEFAULT_MAX_MESSAGE_SIZE, 64 * 1024 * 1024);
    assert_eq!(DEFAULT_MAX_FRAME_SIZE, 4 * 1024 * 1024);

    let default_limits = WebSocketLimits::default();
    assert_eq!(default_limits.max_message_size, DEFAULT_MAX_MESSAGE_SIZE);
    assert_eq!(default_limits.max_frame_size, DEFAULT_MAX_FRAME_SIZE);
    let copy_limits = default_limits;
    assert_eq!(copy_limits, default_limits);
    let debug_limits = format!("{default_limits:?}");
    assert!(debug_limits.contains("WebSocketLimits"));
    assert!(debug_limits.contains("max_message_size"));

    let default_timeouts = WebSocketTimeouts::default();
    assert_eq!(default_timeouts.connect, DEFAULT_CONNECT_TIMEOUT);
    assert_eq!(default_timeouts.request, DEFAULT_REQUEST_TIMEOUT);
    let copy_timeouts = default_timeouts;
    assert_eq!(copy_timeouts, default_timeouts);
    let debug_timeouts = format!("{default_timeouts:?}");
    assert!(debug_timeouts.contains("WebSocketTimeouts"));
    assert!(debug_timeouts.contains("connect"));

    let default_push = WebSocketPushTimeouts::default();
    assert_eq!(default_push.connect, Duration::from_secs(30));
    assert_eq!(default_push.ping_interval, Duration::from_secs(30));
    assert_eq!(default_push.ping_timeout, Duration::from_secs(10));
    assert_eq!(default_push.initial_backoff, Duration::from_millis(500));
    assert_eq!(default_push.max_backoff, Duration::from_secs(30));
    let copy_push = default_push;
    assert_eq!(copy_push, default_push);
    let debug_push = format!("{default_push:?}");
    assert!(debug_push.contains("WebSocketPushTimeouts"));
    assert!(debug_push.contains("ping_interval"));

    let echoed = CloseHandshakeOutcome::EchoedClose {
        code: Some(1000),
        reason: Some("Normal".to_string()),
    };
    assert_eq!(
        echoed,
        CloseHandshakeOutcome::EchoedClose {
            code: Some(1000),
            reason: Some("Normal".to_string()),
        }
    );
    assert_ne!(echoed, CloseHandshakeOutcome::EofWithoutCloseFrame);
    assert_ne!(
        CloseHandshakeOutcome::EofWithoutCloseFrame,
        CloseHandshakeOutcome::ResetWithoutCloseFrame
    );
    let debug_echoed = format!("{echoed:?}");
    assert!(debug_echoed.contains("EchoedClose"));

    let item_reconnected = WebSocketPushItem::Reconnected {
        push_state: Some("state-xyz".to_string()),
        reconnect_count: 3,
    };
    let clone_item = item_reconnected.clone();
    assert_eq!(clone_item, item_reconnected);
    let debug_item = format!("{item_reconnected:?}");
    assert!(debug_item.contains("Reconnected"));
    assert!(debug_item.contains("state-xyz"));
}

#[test]
fn websocket_url_parsing_edges_verification() {
    let plain = parse_websocket_url("ws://example.com/jmap/ws").expect("parse plain ws");
    assert!(!plain.is_tls);
    assert_eq!(plain.host, "example.com");
    assert_eq!(plain.port, 80);
    assert_eq!(plain.dial, "example.com:80");

    let tls = parse_websocket_url("wss://example.com/jmap/ws").expect("parse tls wss");
    assert!(tls.is_tls);
    assert_eq!(tls.host, "example.com");
    assert_eq!(tls.port, 443);
    assert_eq!(tls.dial, "example.com:443");

    let with_port = parse_websocket_url("ws://example.com:8080/jmap").expect("parse port");
    assert_eq!(with_port.port, 8080);
    assert_eq!(with_port.dial, "example.com:8080");

    let bare_no_path = parse_websocket_url("ws://example.com").expect("parse bare");
    assert_eq!(bare_no_path.port, 80);

    let bare_tls_no_path = parse_websocket_url("wss://example.com").expect("parse bare tls");
    assert_eq!(bare_tls_no_path.port, 443);

    let with_query_frag =
        parse_websocket_url("ws://example.com:9000?token=abc#frag").expect("parse query frag");
    assert_eq!(with_query_frag.port, 9000);
    assert_eq!(with_query_frag.host, "example.com");

    let ipv6_plain = parse_websocket_url("ws://[::1]/ws").expect("parse ipv6 plain");
    assert_eq!(ipv6_plain.host, "::1");
    assert_eq!(ipv6_plain.port, 80);
    assert_eq!(ipv6_plain.dial, "[::1]:80");

    let ipv6_tls = parse_websocket_url("wss://[::1]/ws").expect("parse ipv6 tls");
    assert_eq!(ipv6_tls.host, "::1");
    assert_eq!(ipv6_tls.port, 443);
    assert_eq!(ipv6_tls.dial, "[::1]:443");

    let ipv6_custom = parse_websocket_url("ws://[::1]:8443/ws").expect("parse ipv6 custom");
    assert_eq!(ipv6_custom.host, "::1");
    assert_eq!(ipv6_custom.port, 8443);
    assert_eq!(ipv6_custom.dial, "[::1]:8443");

    let invalid_scheme = parse_websocket_url("http://example.com/ws");
    assert!(
        matches!(invalid_scheme, Err(Error::Transport(msg)) if msg.contains("invalid websocket scheme"))
    );

    let unclosed_ipv6 = parse_websocket_url("ws://[::1/ws");
    assert!(
        matches!(unclosed_ipv6, Err(Error::Transport(msg)) if msg.contains("unclosed IPv6 bracket"))
    );

    let invalid_ipv6_suffix = parse_websocket_url("ws://[::1]junk/ws");
    assert!(
        matches!(invalid_ipv6_suffix, Err(Error::Transport(msg)) if msg.contains("invalid characters after IPv6 bracket"))
    );

    let invalid_ipv6_port = parse_websocket_url("ws://[::1]:bad/ws");
    assert!(
        matches!(invalid_ipv6_port, Err(Error::Transport(msg)) if msg.contains("invalid port"))
    );

    let invalid_port = parse_websocket_url("ws://example.com:999999/ws");
    assert!(matches!(invalid_port, Err(Error::Transport(msg)) if msg.contains("invalid port")));

    let missing_host = parse_websocket_url("ws://:8080/ws");
    assert!(matches!(missing_host, Err(Error::Transport(msg)) if msg.contains("missing host")));

    let missing_host_slash = parse_websocket_url("ws:///ws");
    assert!(
        matches!(missing_host_slash, Err(Error::Transport(msg)) if msg.contains("missing host"))
    );
}

#[test]
fn to_http_equivalent_url_and_rebase_verification() {
    assert_eq!(
        to_http_equivalent_url("wss://example.com/jmap/ws"),
        "https://example.com/jmap/ws"
    );
    assert_eq!(
        to_http_equivalent_url("ws://example.com/jmap/ws"),
        "http://example.com/jmap/ws"
    );
    assert_eq!(
        to_http_equivalent_url("https://example.com/api"),
        "https://example.com/api"
    );

    let rebased_wss =
        rebase_websocket_url("wss://internal.lan/ws", "https://public.example.com:8443");
    assert_eq!(rebased_wss, "wss://public.example.com:8443/ws");

    let rebased_ws = rebase_websocket_url("ws://internal.lan:8080/ws", "http://public.example.com");
    assert_eq!(rebased_ws, "ws://public.example.com/ws");

    let rebased_origin_http =
        rebase_websocket_url("custom://internal.lan/ws", "http://public.example.com");
    assert_eq!(rebased_origin_http, "ws://public.example.com/ws");
}

#[test]
fn inbound_message_parsing_mutants_verification() {
    let binary = tungstenite::Message::Binary(vec![1, 2, 3].into());
    assert_eq!(parse_inbound_message(&binary), InboundFrameAction::Ignored);

    let ping = tungstenite::Message::Ping(vec![9, 8, 7].into());
    assert_eq!(
        parse_inbound_message(&ping),
        InboundFrameAction::Ping(vec![9, 8, 7])
    );

    let pong = tungstenite::Message::Pong(vec![4, 5, 6].into());
    assert_eq!(
        parse_inbound_message(&pong),
        InboundFrameAction::Pong(vec![4, 5, 6])
    );

    let close_with_reason = tungstenite::Message::Close(Some(tungstenite::protocol::CloseFrame {
        code: tungstenite::protocol::frame::coding::CloseCode::Normal,
        reason: "done".into(),
    }));
    assert_eq!(
        parse_inbound_message(&close_with_reason),
        InboundFrameAction::Close(Some("done".to_string()))
    );

    let close_no_frame = tungstenite::Message::Close(None);
    assert_eq!(
        parse_inbound_message(&close_no_frame),
        InboundFrameAction::Close(None)
    );

    assert_eq!(parse_inbound_text("not json"), InboundFrameAction::Ignored);
    assert_eq!(parse_inbound_text("12345"), InboundFrameAction::Ignored);
    assert_eq!(parse_inbound_text("{}"), InboundFrameAction::Ignored);
    assert_eq!(
        parse_inbound_text(r#"{"@type":"UnknownType"}"#),
        InboundFrameAction::Ignored
    );

    // Response with id in extra/requestId
    let resp_extra = r#"{"@type":"Response","methodResponses":[],"requestId":"extra-id-123"}"#;
    match parse_inbound_text(resp_extra) {
        InboundFrameAction::Response { id, response, .. } => {
            assert_eq!(id.as_deref(), Some("extra-id-123"));
            assert_eq!(response.id.as_deref(), Some("extra-id-123"));
        }
        other => panic!("expected Response action, got {:?}", other),
    }

    // Response with explicit id
    let resp_explicit = r#"{"@type":"Response","methodResponses":[],"id":"explicit-456"}"#;
    match parse_inbound_text(resp_explicit) {
        InboundFrameAction::Response { id, response, .. } => {
            assert_eq!(id.as_deref(), Some("explicit-456"));
            assert_eq!(response.id.as_deref(), Some("explicit-456"));
        }
        other => panic!("expected Response action, got {:?}", other),
    }

    // Response with invalid structure
    let resp_invalid = r#"{"@type":"Response","methodResponses":"not-a-list"}"#;
    assert_eq!(
        parse_inbound_text(resp_invalid),
        InboundFrameAction::Ignored
    );

    // RequestError with id in extra/requestId
    let err_extra = r#"{"@type":"RequestError","type":"urn:ietf:params:jmap:error:limit","requestId":"err-req-789"}"#;
    match parse_inbound_text(err_extra) {
        InboundFrameAction::RequestError { id, error } => {
            assert_eq!(id.as_deref(), Some("err-req-789"));
            assert_eq!(error.id.as_deref(), Some("err-req-789"));
        }
        other => panic!("expected RequestError action, got {:?}", other),
    }

    // RequestError with explicit id
    let err_explicit = r#"{"@type":"RequestError","type":"urn:ietf:params:jmap:error:unknownCapability","id":"err-exp-101"}"#;
    match parse_inbound_text(err_explicit) {
        InboundFrameAction::RequestError { id, error } => {
            assert_eq!(id.as_deref(), Some("err-exp-101"));
            assert_eq!(error.id.as_deref(), Some("err-exp-101"));
        }
        other => panic!("expected RequestError action, got {:?}", other),
    }

    // RequestError with invalid structure
    let err_invalid = r#"{"@type":"RequestError","type":12345}"#;
    assert_eq!(parse_inbound_text(err_invalid), InboundFrameAction::Ignored);

    // StateChange with non-empty pushState
    let state_with_push =
        r#"{"@type":"StateChange","changed":{"acc1":{"Mailbox":"s2"}},"pushState":"tok-abc"}"#;
    match parse_inbound_text(state_with_push) {
        InboundFrameAction::StateChange {
            state_change,
            push_state,
            ..
        } => {
            assert_eq!(push_state.as_deref(), Some("tok-abc"));
            assert!(
                state_change
                    .changed
                    .contains_key(&jmap_proto::Id::new("acc1"))
            );
        }
        other => panic!("expected StateChange action, got {:?}", other),
    }

    // StateChange with empty pushState
    let state_empty_push =
        r#"{"@type":"StateChange","changed":{"acc1":{"Mailbox":"s3"}},"pushState":""}"#;
    match parse_inbound_text(state_empty_push) {
        InboundFrameAction::StateChange { push_state, .. } => {
            assert_eq!(push_state, None);
        }
        other => panic!("expected StateChange action, got {:?}", other),
    }

    // StateChange with invalid structure
    let state_invalid = r#"{"@type":"StateChange","changed":"invalid"}"#;
    assert_eq!(
        parse_inbound_text(state_invalid),
        InboundFrameAction::Ignored
    );
}

#[test]
fn websocket_session_capability_advertisement_errors() {
    // Session without websocket capability
    let server_no_ws = {
        let server =
            Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind session http server"));
        let origin = format!("http://{}", server.server_addr());
        let running = Arc::new(AtomicBool::new(true));
        let s_server = Arc::clone(&server);
        let s_running = Arc::clone(&running);
        let s_origin = origin.clone();
        let handle = common::BoundedThread::spawn("no-ws-session-http", move || {
            while s_running.load(Ordering::Relaxed) {
                let request = match s_server.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(req)) => req,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                let session = json!({
                    "username": "tester@example.com",
                    "apiUrl": format!("{s_origin}/api"),
                    "downloadUrl": format!("{s_origin}/download/{{blobId}}"),
                    "uploadUrl": format!("{s_origin}/upload"),
                    "eventSourceUrl": format!("{s_origin}/eventsource"),
                    "state": "s1",
                    "accounts": {},
                    "primaryAccounts": {},
                    "capabilities": {
                        "urn:ietf:params:jmap:core": {}
                    }
                });
                let body = serde_json::to_vec(&session).unwrap();
                let response = tiny_http::Response::new(
                    tiny_http::StatusCode(200),
                    vec![
                        tiny_http::Header::from_bytes(
                            &b"Content-Type"[..],
                            &b"application/json"[..],
                        )
                        .unwrap(),
                    ],
                    std::io::Cursor::new(body),
                    None,
                    None,
                );
                let _ = request.respond(response);
            }
        });
        TestHttpServer {
            origin,
            running,
            handle: Some(handle),
        }
    };

    let client_no_ws = client_for_session(&server_no_ws.origin);
    let connect_res = WebSocketConnection::connect(&client_no_ws);
    assert!(
        matches!(connect_res, Err(Error::Protocol(msg)) if msg.contains("does not advertise websocket capability"))
    );

    let push_res =
        WebSocketPushSubscription::start(&client_no_ws, &[], WebSocketPushTimeouts::default());
    assert!(
        matches!(push_res, Err(Error::Protocol(msg)) if msg.contains("does not advertise websocket capability"))
    );

    // Session with empty URL
    let server_empty_url = start_session_server("   ".to_string(), true);
    let client_empty_url = client_for_session(&server_empty_url.origin);
    let conn_empty = WebSocketConnection::connect(&client_empty_url);
    assert!(
        matches!(conn_empty, Err(Error::Protocol(msg)) if msg.contains("missing a non-empty url"))
    );

    let push_empty =
        WebSocketPushSubscription::start(&client_empty_url, &[], WebSocketPushTimeouts::default());
    assert!(
        matches!(push_empty, Err(Error::Protocol(msg)) if msg.contains("missing a non-empty url"))
    );

    // Session with supportsPush = false for push subscription
    let server_no_push = start_session_server("ws://127.0.0.1:9/ws".to_string(), false);
    let client_no_push = client_for_session(&server_no_push.origin);
    let push_disabled =
        WebSocketPushSubscription::start(&client_no_push, &[], WebSocketPushTimeouts::default());
    assert!(
        matches!(push_disabled, Err(Error::Protocol(msg)) if msg.contains("does not advertise push support"))
    );
}

#[test]
fn websocket_connection_ipv6_host_header_formatting() {
    let listener = TcpListener::bind("[::1]:0").expect("bind ipv6 tcp listener");
    let port = listener.local_addr().unwrap().port();
    let seen_host = Arc::new(Mutex::new(None));
    let seen_clone = Arc::clone(&seen_host);
    let stop = common::stop_flag();
    let stop_srv = Arc::clone(&stop);
    let (release_tx, release_rx) = mpsc::channel();

    let server_handle = common::BoundedThread::spawn("ipv6-ws-server", move || {
        if let Some(stream) = common::accept_bounded(&listener, &stop_srv, Duration::from_secs(5)) {
            let callback =
                |req: &tungstenite::handshake::server::Request,
                 mut resp: tungstenite::handshake::server::Response| {
                    if let Some(host) = req.headers().get("Host") {
                        *seen_clone.lock().unwrap() = Some(host.to_str().unwrap().to_owned());
                    }
                    resp.headers_mut().insert(
                        "Sec-WebSocket-Protocol",
                        tungstenite::http::HeaderValue::from_static("jmap"),
                    );
                    Ok(resp)
                };
            if let Ok(mut ws) = tungstenite::accept_hdr(stream, callback) {
                // Keep the socket open until the client finishes inspecting
                // `is_closed()` and starts its own close, avoiding a race
                // with an immediate server-side close frame.
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                let _ = ws.close(None);
                let _ = ws.flush();
            }
        }
    });

    let ws_url = format!("ws://[::1]:{port}/jmap/ws");
    let session_server = start_session_server(ws_url, false);
    let client = client_for_session(&session_server.origin);

    let conn = WebSocketConnection::connect(&client).expect("connect to ipv6 websocket");
    assert_eq!(conn.url(), format!("ws://[::1]:{port}/jmap/ws"));
    assert!(!conn.supports_push());
    assert!(!conn.is_closed());
    let _ = release_tx.send(());
    let _ = conn.close();

    stop.store(true, Ordering::Release);
    server_handle.finish_within(Duration::from_secs(5));
    let host_header = seen_host.lock().unwrap().take().expect("saw Host header");
    // RFC 7230 §5.4: IPv6 Host header MUST be bracketed: [::1]:port
    assert_eq!(host_header, format!("[::1]:{port}"));
}

struct TestWsServer {
    port: u16,
    running: Arc<AtomicBool>,
    handle: Option<common::BoundedThread<()>>,
}

impl TestWsServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(tungstenite::WebSocket<std::net::TcpStream>) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock ws listener");
        let port = listener.local_addr().unwrap().port();
        let running = Arc::new(AtomicBool::new(true));
        let s_running = Arc::clone(&running);

        let handle = common::BoundedThread::spawn("mock-ws-server", move || {
            listener.set_nonblocking(true).unwrap();
            while s_running.load(Ordering::Relaxed) {
                let stream = match listener.accept() {
                    Ok((s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
                        s
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                let callback =
                    |_req: &tungstenite::handshake::server::Request,
                     mut resp: tungstenite::handshake::server::Response| {
                        resp.headers_mut().insert(
                            "Sec-WebSocket-Protocol",
                            tungstenite::http::HeaderValue::from_static("jmap"),
                        );
                        Ok(resp)
                    };
                if let Ok(ws) = tungstenite::accept_hdr(stream, callback) {
                    handler(ws);
                }
            }
        });

        Self {
            port,
            running,
            handle: Some(handle),
        }
    }
}

impl Drop for TestWsServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.finish_within(Duration::from_secs(5));
        }
    }
}

#[test]
fn websocket_connection_auto_id_call_and_push_enable_disable() {
    let ws_server = TestWsServer::start(|mut ws| {
        // Read 1: Request with auto-assigned ID
        let msg = ws.read().expect("read request 1");
        let text = msg.to_text().unwrap();
        let val: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(val["@type"], "Request");
        let id = val["id"].as_str().unwrap();
        assert!(id.starts_with("req-"), "auto id must start with req-: {id}");
        let resp = json!({
            "@type": "Response",
            "id": id,
            "methodResponses": [["Core/echo", {"hello": "world"}, "c1"]]
        });
        ws.send(tungstenite::Message::Text(resp.to_string().into()))
            .unwrap();

        // Read 2: PushEnable
        let msg = ws.read().expect("read push enable");
        let text = msg.to_text().unwrap();
        let val: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(val["@type"], "WebSocketPushEnable");
        assert_eq!(val["pushState"], "token-1");
        assert_eq!(val["dataTypes"], json!(["Email", "Mailbox"]));

        // Read 3: PushDisable
        let msg = ws.read().expect("read push disable");
        let text = msg.to_text().unwrap();
        let val: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(val["@type"], "WebSocketPushDisable");

        // Read 4: Request via call()
        let msg = ws.read().expect("read call request");
        let text = msg.to_text().unwrap();
        let val: serde_json::Value = serde_json::from_str(text).unwrap();
        let call_id = val["id"].as_str().unwrap();
        let resp = json!({
            "@type": "Response",
            "id": call_id,
            "methodResponses": [["Mailbox/get", {"list": []}, "m1"]]
        });
        ws.send(tungstenite::Message::Text(resp.to_string().into()))
            .unwrap();
    });

    let session_server =
        start_session_server(format!("ws://127.0.0.1:{}/ws", ws_server.port), true);
    let client = client_for_session(&session_server.origin);

    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(5),
        request: Duration::from_millis(500),
    };
    let conn = WebSocketConnection::connect_with_timeouts(&client, timeouts).expect("connect ws");
    assert!(conn.supports_push());
    assert!(!conn.is_closed());

    // 1. send_request with id = None (auto ID)
    let req = jmap_proto::websocket::WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
    let response = conn.send_request(req).expect("send request auto ID");
    assert_eq!(response.method_responses.len(), 1);
    assert_eq!(response.method_responses[0].name, "Core/echo");

    // 2. enable_push
    conn.enable_push(Some(&["Email", "Mailbox"]), Some("token-1"))
        .expect("enable push");

    // 3. disable_push
    conn.disable_push().expect("disable push");

    // 4. call()
    let inv = jmap_proto::request::Invocation::new("Mailbox/get", &json!({}), "m1")
        .expect("create invocation");
    let method_resps = conn
        .call(["urn:ietf:params:jmap:mail"], [inv])
        .expect("call method");
    assert_eq!(method_resps.len(), 1);
    assert_eq!(method_resps[0].name, "Mailbox/get");

    // Idempotent close
    conn.close().expect("close 1");
    conn.close().expect("close 2 (idempotent)");
    assert!(conn.is_closed());

    // send_request on closed connection fails
    let post_close_req =
        jmap_proto::websocket::WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
    let err = conn.send_request(post_close_req);
    assert!(matches!(err, Err(Error::Transport(msg)) if msg.contains("connection is closed")));

    // close_with_outcome on closed connection fails
    let outcome_err = conn.close_with_outcome();
    assert!(matches!(outcome_err, Err(Error::Transport(msg)) if msg.contains("already closed")));
}

#[test]
fn websocket_connection_ping_pong_and_request_timeout() {
    let ws_server = TestWsServer::start(|mut ws| {
        // Send a ping control frame from server to client
        let _ = ws.send(tungstenite::Message::Ping(vec![0xAA, 0xBB].into()));
        let _ = ws.flush();

        // Read the request from client
        let _ = ws.read();

        // Sleep to let client request time out while holding connection open
        thread::sleep(Duration::from_millis(300));
    });

    let session_server =
        start_session_server(format!("ws://127.0.0.1:{}/ws", ws_server.port), false);
    let client = client_for_session(&session_server.origin);

    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(5),
        request: Duration::from_millis(80),
    };
    let conn = WebSocketConnection::connect_with_timeouts(&client, timeouts).expect("connect ws");

    let req = jmap_proto::websocket::WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
    let err = conn.send_request(req);
    assert!(
        matches!(err, Err(Error::Transport(msg)) if msg.contains("websocket request timed out"))
    );
}

#[test]
fn websocket_push_subscription_lifecycle_and_methods() {
    let ws_server = TestWsServer::start(|mut ws| {
        // Read WebSocketPushEnable
        let msg = ws.read().expect("read push enable");
        let text = msg.to_text().unwrap();
        let val: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(val["@type"], "WebSocketPushEnable");

        // Push a StateChange notification
        let push_msg = json!({
            "@type": "StateChange",
            "changed": {
                "acc1": {
                    "Email": "state-v1"
                }
            },
            "pushState": "pstate-42"
        });
        ws.send(tungstenite::Message::Text(push_msg.to_string().into()))
            .unwrap();
        ws.flush().unwrap();

        // Keep connection open until client closes
        let _ = ws.read();
    });

    let session_server =
        start_session_server(format!("ws://127.0.0.1:{}/ws", ws_server.port), true);
    let client = client_for_session(&session_server.origin);

    let timeouts = WebSocketPushTimeouts {
        connect: Duration::from_secs(5),
        ping_interval: Duration::from_secs(10),
        ping_timeout: Duration::from_secs(5),
        initial_backoff: Duration::from_millis(100),
        max_backoff: Duration::from_secs(1),
    };

    let mut sub = WebSocketPushSubscription::start(&client, &["Email"], timeouts)
        .expect("start push subscription");

    assert_eq!(sub.reconnect_count(), 0);
    assert_eq!(sub.push_state(), None);
    assert!(!sub.cancel_flag().is_cancelled());

    // Receive the pushed state change
    let change = sub
        .recv_timeout(Duration::from_secs(3))
        .expect("receive pushed state change");
    assert!(change.changed.contains_key(&jmap_proto::Id::new("acc1")));
    assert_eq!(sub.push_state().as_deref(), Some("pstate-42"));

    // Verify recv_timeout returns None when nothing is sent within timeout
    let timeout_item = sub.recv_timeout(Duration::from_millis(50));
    assert!(timeout_item.is_none());

    // Check shared headers and setter
    let headers = sub.shared_headers();
    sub.set_headers(vec![("X-Custom".to_string(), "val".to_string())]);
    let headers_debug = format!("{headers:?}");
    assert!(headers_debug.contains("header_count: 1"));

    // Connection dropper can shut down connection
    let dropper = sub.connection_dropper();
    dropper();

    // Idempotent stop
    sub.stop();
    sub.stop();
}

#[test]
fn websocket_connection_cancellation_pre_and_inflight() {
    let ws_server = TestWsServer::start(|mut ws| {
        // Read request 1 (will be cancelled while awaiting response)
        let _ = ws.read();
        // Server intentionally takes long to answer
        thread::sleep(Duration::from_millis(500));
    });

    let session_server =
        start_session_server(format!("ws://127.0.0.1:{}/ws", ws_server.port), false);
    let client = client_for_session(&session_server.origin);

    let conn = WebSocketConnection::connect(&client).expect("connect ws");

    // 1. Pre-cancelled CancelScope returns Err(Error::Cancelled)
    let pre_cancel = CancelFlag::new();
    pre_cancel.cancel();
    {
        let _scope = CancelScope::install(&pre_cancel);
        let req = jmap_proto::websocket::WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
        let err = conn.send_request(req);
        assert!(matches!(err, Err(Error::Cancelled)));
    }

    // 2. Cancelled inflight while awaiting response returns Err(Error::Cancelled)
    let inflight_cancel = CancelFlag::new();
    let inflight_clone = inflight_cancel.clone();
    let inflight_thread = common::BoundedThread::spawn("ws-inflight-cancel", move || {
        thread::sleep(Duration::from_millis(50));
        inflight_clone.cancel();
    });

    {
        let _scope = CancelScope::install(&inflight_cancel);
        let req = jmap_proto::websocket::WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
        let err = conn.send_request(req);
        assert!(matches!(err, Err(Error::Cancelled)));
    }
    inflight_thread.join_timeout(Duration::from_secs(5));
}

#[test]
fn websocket_connection_close_outcome_echo_none_and_reset() {
    // 1. Server returns Close frame with no code/reason (None)
    let ws_server_none = TestWsServer::start(|mut ws| {
        let _ = ws.read(); // Read client close frame
        let _ = ws.send(tungstenite::Message::Close(None));
        let _ = ws.flush();
    });

    let session_server_none =
        start_session_server(format!("ws://127.0.0.1:{}/ws", ws_server_none.port), false);
    let client_none = client_for_session(&session_server_none.origin);
    let conn_none = WebSocketConnection::connect(&client_none).expect("connect ws");
    let outcome_none = conn_none
        .close_with_outcome()
        .expect("close with outcome none");
    assert_eq!(
        outcome_none,
        CloseHandshakeOutcome::EchoedClose {
            code: Some(1000),
            reason: Some("Normal closure".to_string()),
        }
    );

    // 2. Server drops stream with TCP RST (set_linger Duration::ZERO)
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp listener");
    let rst_port = listener.local_addr().unwrap().port();
    let rst_stop = common::stop_flag();
    let rst_stop_srv = Arc::clone(&rst_stop);
    let rst_handle = common::BoundedThread::spawn("ws-rst-server", move || {
        if let Some(stream) =
            common::accept_bounded(&listener, &rst_stop_srv, Duration::from_secs(5))
        {
            let callback =
                |_req: &tungstenite::handshake::server::Request,
                 mut resp: tungstenite::handshake::server::Response| {
                    resp.headers_mut().insert(
                        "Sec-WebSocket-Protocol",
                        tungstenite::http::HeaderValue::from_static("jmap"),
                    );
                    Ok(resp)
                };
            if let Ok(mut ws) = tungstenite::accept_hdr(stream, callback) {
                let _ = ws.read(); // Read client close frame
                let tcp = ws.into_inner();
                let _ = tcp.shutdown(std::net::Shutdown::Both);
                drop(tcp); // Closes stream without close frame
            }
        }
    });

    let session_server_rst = start_session_server(format!("ws://127.0.0.1:{rst_port}/ws"), false);
    let client_rst = client_for_session(&session_server_rst.origin);
    let conn_rst = WebSocketConnection::connect(&client_rst).expect("connect ws");
    let outcome_rst = conn_rst.close_with_outcome().expect("close outcome rst");
    assert!(
        matches!(
            outcome_rst,
            CloseHandshakeOutcome::ResetWithoutCloseFrame
                | CloseHandshakeOutcome::EofWithoutCloseFrame
        ),
        "expected Reset or Eof outcome, got {outcome_rst:?}"
    );
    rst_stop.store(true, Ordering::Release);
    rst_handle.finish_within(Duration::from_secs(5));
}
