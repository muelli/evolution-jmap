// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Targeted branch-coverage tests for `jmap_blocking::websocket`.
//!
//! Covers user-reachable error, security, keepalive, close-handshake,
//! TLS-failure, rebasing, and push-subscription paths.

#![cfg(feature = "websocket")]
#![allow(clippy::result_large_err)]

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::transport::{CancelFlag, CancelScope};
use jmap_blocking::websocket::{
    CloseHandshakeOutcome, WebSocketConnection, WebSocketPushItem, WebSocketPushSubscription,
    WebSocketPushTimeouts, WebSocketTimeouts, tungstenite,
};
use jmap_blocking::{Client, Credentials, Error};
use jmap_proto::websocket::WebSocketRequest;
use serde_json::json;

struct SessionHttpServer {
    origin: String,
    running: Arc<AtomicBool>,
    handle: Option<common::BoundedThread<()>>,
}

impl Drop for SessionHttpServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.finish_within(Duration::from_secs(5));
        }
    }
}

fn start_session_server(ws_url: String, max_size_request: u64) -> SessionHttpServer {
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind http server"));
    let origin = format!("http://{}", server.server_addr());
    let running = Arc::new(AtomicBool::new(true));
    let s_server = Arc::clone(&server);
    let s_running = Arc::clone(&running);
    let s_origin = origin.clone();

    let handle = common::BoundedThread::spawn("ws-cov-session", move || {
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
                "capabilities": {
                    "urn:ietf:params:jmap:core": {
                        "maxSizeUpload": 50000000,
                        "maxConcurrentUpload": 4,
                        "maxSizeRequest": max_size_request,
                        "maxConcurrentRequests": 4,
                        "maxCallsInRequest": 16,
                        "maxObjectsInGet": 500,
                        "maxObjectsInSet": 500,
                        "collationAlgorithms": []
                    },
                    "urn:ietf:params:jmap:websocket": {
                        "url": ws_url,
                        "supportsPush": true
                    }
                }
            });
            let body = serde_json::to_vec(&session).unwrap();
            let header =
                tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                    .unwrap();
            let _ = request.respond(tiny_http::Response::from_data(body).with_header(header));
        }
    });

    SessionHttpServer {
        origin,
        running,
        handle: Some(handle),
    }
}

fn accept_jmap(stream: TcpStream) -> tungstenite::WebSocket<TcpStream> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    tungstenite::accept_hdr(
        stream,
        |_req: &tungstenite::handshake::server::Request,
         mut resp: tungstenite::handshake::server::Response| {
            resp.headers_mut().insert(
                "Sec-WebSocket-Protocol",
                tungstenite::http::HeaderValue::from_static("jmap"),
            );
            Ok(resp)
        },
    )
    .expect("accept jmap ws")
}

#[test]
fn rebase_origin_rewrites_websocket_connect_and_push_urls() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind combined listener");
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let stop = common::stop_flag();
    let s_stop = Arc::clone(&stop);
    let s_origin = origin.clone();

    let server = common::BoundedThread::spawn("ws-rebase-srv", move || {
        // Connection 1: serve /.well-known/jmap advertising an unreachable internal WS host.
        if let Some(mut stream) = common::accept_bounded(&listener, &s_stop, Duration::from_secs(5))
        {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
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
                "primaryAccounts": {"urn:ietf:params:jmap:core": "acc1"},
                "capabilities": {
                    "urn:ietf:params:jmap:core": {
                        "maxSizeUpload": 50000000,
                        "maxConcurrentUpload": 4,
                        "maxSizeRequest": 10000000,
                        "maxConcurrentRequests": 4,
                        "maxCallsInRequest": 16,
                        "maxObjectsInGet": 500,
                        "maxObjectsInSet": 500,
                        "collationAlgorithms": []
                    },
                    "urn:ietf:params:jmap:websocket": {
                        "url": "ws://internal.invalid:9/jmap/ws",
                        "supportsPush": true
                    }
                }
            });
            let body = serde_json::to_vec(&session).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
        // Connection 2: WebSocketConnection request/response on the rebased origin.
        if let Some(stream) = common::accept_bounded(&listener, &s_stop, Duration::from_secs(5)) {
            let mut ws = accept_jmap(stream);
            if let Ok(msg) = ws.read()
                && let Ok(text) = msg.to_text()
            {
                let val: serde_json::Value = serde_json::from_str(text).unwrap();
                let resp = json!({
                    "@type": "Response",
                    "id": val["id"],
                    "methodResponses": [["Core/echo", {"rebased": true}, "c1"]]
                });
                let _ = ws.send(tungstenite::Message::Text(resp.to_string().into()));
                let _ = ws.flush();
            }
            let _ = ws.read();
        }
        // Connection 3: WebSocketPushSubscription on the rebased origin.
        if let Some(stream) = common::accept_bounded(&listener, &s_stop, Duration::from_secs(5)) {
            let mut ws = accept_jmap(stream);
            let _ = ws.read(); // WebSocketPushEnable
            let push = json!({
                "@type": "StateChange",
                "changed": {"acc1": {"Email": "r1"}},
                "pushState": "rebased-ps"
            });
            let _ = ws.send(tungstenite::Message::Text(push.to_string().into()));
            let _ = ws.flush();
            let _ = ws.read();
        }
    });

    let client = Client::builder()
        .rebase_urls_to_origin(true)
        .connect(&origin, Credentials::bearer("secret-token"))
        .expect("connect client");

    let conn = WebSocketConnection::connect(&client).expect("connect rebased websocket");
    assert_eq!(conn.url(), format!("ws://127.0.0.1:{port}/jmap/ws"));
    let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .call("Core/echo", &json!({}), "c1")
        .unwrap();
    let resp = conn.send_request(req).expect("rebased echo");
    assert_eq!(resp.method_responses.len(), 1);
    drop(conn);

    let mut sub =
        WebSocketPushSubscription::start(&client, &["Email"], WebSocketPushTimeouts::default())
            .expect("start rebased push");
    let change = sub
        .recv_timeout(Duration::from_secs(3))
        .expect("receive push on rebased ws");
    assert!(change.changed.contains_key(&jmap_proto::Id::new("acc1")));
    sub.stop();

    stop.store(true, Ordering::Release);
    server.finish_within(Duration::from_secs(5));
}

#[test]
fn cross_origin_websocket_withholds_authorization_header() {
    // Bind on 0.0.0.0 so the endpoint host is non-loopback (0.0.0.0 is not loopback)
    // and differs in origin from the 127.0.0.1 session server, so may_carry_credentials is false.
    let listener = TcpListener::bind("0.0.0.0:0").expect("bind ws listener");
    let ws_port = listener.local_addr().unwrap().port();
    let stop = common::stop_flag();
    let s_stop = Arc::clone(&stop);
    let seen_auth = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let s_auth = Arc::clone(&seen_auth);

    let server = common::BoundedThread::spawn("ws-cross-origin-srv", move || {
        for _ in 0..2 {
            let Some(stream) = common::accept_bounded(&listener, &s_stop, Duration::from_secs(5))
            else {
                break;
            };
            let auth_ref = Arc::clone(&s_auth);
            let ws = tungstenite::accept_hdr(
                stream,
                move |req: &tungstenite::handshake::server::Request,
                      mut resp: tungstenite::handshake::server::Response| {
                    let hdr = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    auth_ref.lock().unwrap().push(hdr);
                    resp.headers_mut().insert(
                        "Sec-WebSocket-Protocol",
                        tungstenite::http::HeaderValue::from_static("jmap"),
                    );
                    Ok(resp)
                },
            );
            if let Ok(mut ws) = ws {
                let _ = ws.get_ref().set_read_timeout(Some(Duration::from_secs(2)));
                let _ = ws.read();
            }
        }
    });

    let session = start_session_server(format!("ws://0.0.0.0:{ws_port}/ws"), 10_000_000);
    let client = Client::connect(&session.origin, Credentials::bearer("top-secret-bearer"))
        .expect("connect client");

    let conn = WebSocketConnection::connect(&client).expect("connect cross-origin ws");
    let dbg_conn = format!("{conn:?}");
    assert!(dbg_conn.contains("WebSocketConnection"));
    assert!(!dbg_conn.contains("top-secret-bearer"));
    conn.close().expect("close");
    drop(conn);

    let mut sub = WebSocketPushSubscription::start(
        &client,
        &["Email"],
        WebSocketPushTimeouts {
            connect: Duration::from_secs(2),
            ..WebSocketPushTimeouts::default()
        },
    )
    .expect("start cross-origin push");
    let item = sub.recv_item_timeout(Duration::from_secs(3));
    assert_eq!(item, Some(WebSocketPushItem::Connected));
    let dbg_sub = format!("{sub:?}");
    assert!(dbg_sub.contains("WebSocketPushSubscription"));
    assert!(!dbg_sub.contains("top-secret-bearer"));
    sub.stop();

    stop.store(true, Ordering::Release);
    server.finish_within(Duration::from_secs(5));

    let headers = seen_auth.lock().unwrap();
    assert_eq!(headers.len(), 2, "both connect and push must reach server");
    assert_eq!(
        headers[0], None,
        "WebSocketConnection must not send Authorization to a non-loopback plain ws origin"
    );
    assert_eq!(
        headers[1], None,
        "WebSocketPushSubscription must not send Authorization to a non-loopback plain ws origin"
    );
}

#[test]
fn request_exceeding_max_size_request_is_rejected_before_wire() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ws listener");
    let ws_port = listener.local_addr().unwrap().port();
    let frames_seen = Arc::new(AtomicUsize::new(0));
    let s_frames = Arc::clone(&frames_seen);
    let stop = common::stop_flag();
    let s_stop = Arc::clone(&stop);

    let server = common::BoundedThread::spawn("ws-maxsize-srv", move || {
        if let Some(stream) = common::accept_bounded(&listener, &s_stop, Duration::from_secs(5)) {
            let mut ws = accept_jmap(stream);
            let _ = ws
                .get_ref()
                .set_read_timeout(Some(Duration::from_millis(200)));
            while let Ok(msg) = ws.read() {
                if msg.is_text() || msg.is_binary() {
                    s_frames.fetch_add(1, Ordering::SeqCst);
                }
                if msg.is_close() {
                    break;
                }
            }
        }
    });

    let session = start_session_server(format!("ws://127.0.0.1:{ws_port}/ws"), 128);
    let client = Client::connect(&session.origin, Credentials::none()).expect("connect");
    let conn = WebSocketConnection::connect(&client).expect("connect ws");

    let oversized = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .call("Core/echo", &json!({"pad": "x".repeat(512)}), "c1")
        .unwrap();
    let err = conn.send_request(oversized);
    assert!(
        matches!(err, Err(Error::RequestTooLarge { size, limit }) if limit == 128 && size > 128),
        "expected RequestTooLarge, got {err:?}"
    );
    conn.close().expect("close");
    drop(conn);

    stop.store(true, Ordering::Release);
    server.finish_within(Duration::from_secs(5));
    assert_eq!(
        frames_seen.load(Ordering::SeqCst),
        0,
        "oversized request must never reach the wire"
    );
}

#[test]
fn wss_against_non_tls_peer_sends_tls_client_hello_and_fails_cleanly() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind tls listener");
    let port = listener.local_addr().unwrap().port();
    let first_bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let s_bytes = Arc::clone(&first_bytes);
    let stop = common::stop_flag();
    let s_stop = Arc::clone(&stop);

    let server = common::BoundedThread::spawn("ws-nontls-srv", move || {
        while !s_stop.load(Ordering::Relaxed) {
            let Some(mut stream) =
                common::accept_bounded(&listener, &s_stop, Duration::from_millis(200))
            else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut b = [0u8; 1];
            if stream.read_exact(&mut b).is_ok() {
                s_bytes.lock().unwrap().push(b[0]);
            }
            // Reply with plain HTTP so the TLS client rejects the record cleanly.
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            let _ = stream.flush();
            drop(stream);
        }
    });

    let session = start_session_server(format!("wss://127.0.0.1:{port}/ws"), 10_000_000);
    let client = Client::connect(&session.origin, Credentials::none()).expect("connect");

    let conn_err = WebSocketConnection::connect_with_timeouts(
        &client,
        WebSocketTimeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(2),
        },
    );
    assert!(
        matches!(conn_err, Err(Error::Transport(_))),
        "expected TLS transport failure, got {conn_err:?}"
    );

    let mut sub = WebSocketPushSubscription::start(
        &client,
        &["Email"],
        WebSocketPushTimeouts {
            connect: Duration::from_secs(2),
            initial_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(100),
            ..WebSocketPushTimeouts::default()
        },
    )
    .expect("start wss push");

    let deadline = Instant::now() + Duration::from_secs(2);
    while first_bytes.lock().unwrap().len() < 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }
    sub.stop();

    stop.store(true, Ordering::Release);
    server.finish_within(Duration::from_secs(5));

    let seen = first_bytes.lock().unwrap();
    assert!(
        seen.len() >= 2,
        "expected both connect and push to attempt TLS, saw {seen:?}"
    );
    // 0x16 is the TLS Handshake record content type (RFC 8446).
    assert_eq!(seen[0], 0x16, "wss connect must start a TLS ClientHello");
    assert_eq!(seen[1], 0x16, "wss push must start a TLS ClientHello");
}

#[test]
fn connect_errors_unreachable_zero_timeout_cancelled_and_invalid_uri() {
    // Allocate a loopback port and close it immediately so TCP connect fails with ConnectionRefused.
    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind temp port");
        l.local_addr().unwrap().port()
    };

    let session_refused =
        start_session_server(format!("ws://127.0.0.1:{closed_port}/ws"), 10_000_000);
    let client_refused =
        Client::connect(&session_refused.origin, Credentials::none()).expect("connect");

    // 1. Connection refused returns Unreachable.
    let err_refused = WebSocketConnection::connect_with_timeouts(
        &client_refused,
        WebSocketTimeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(2),
        },
    );
    assert!(
        matches!(err_refused, Err(Error::Unreachable(_))),
        "expected Unreachable on refused port, got {err_refused:?}"
    );

    // 2. Zero connect timeout hits remaining.is_zero() before dialing.
    let err_zero = WebSocketConnection::connect_with_timeouts(
        &client_refused,
        WebSocketTimeouts {
            connect: Duration::ZERO,
            request: Duration::from_secs(2),
        },
    );
    assert!(
        matches!(err_zero, Err(Error::Unreachable(ref m)) if m.contains("could not connect to")),
        "expected zero-timeout Unreachable, got {err_zero:?}"
    );

    // 3. Pre-cancelled CancelScope fails before dialing with Error::Cancelled.
    let cancel = CancelFlag::new();
    cancel.cancel();
    {
        let _scope = CancelScope::install(&cancel);
        let err_cancel = WebSocketConnection::connect(&client_refused);
        assert!(
            matches!(err_cancel, Err(Error::Cancelled)),
            "expected Error::Cancelled, got {err_cancel:?}"
        );
    }

    // 4. Push subscription against an unreachable port backs off cleanly and stop() works.
    let mut sub = WebSocketPushSubscription::start(
        &client_refused,
        &["Email"],
        WebSocketPushTimeouts {
            connect: Duration::from_millis(200),
            initial_backoff: Duration::from_millis(40),
            max_backoff: Duration::from_millis(80),
            ..WebSocketPushTimeouts::default()
        },
    )
    .expect("start push against refused port");
    // Drop connection while no socket is active must not panic.
    sub.drop_connection();
    (sub.connection_dropper())();
    thread::sleep(Duration::from_millis(80));
    sub.stop();
    sub.drop_connection();
    (sub.connection_dropper())();

    // 5. Invalid URI (space in path) rejected by both connect and push start.
    let live_listener = TcpListener::bind("127.0.0.1:0").expect("bind live port");
    let live_port = live_listener.local_addr().unwrap().port();
    let _accept_guard = thread::spawn(move || {
        let _ = live_listener.accept();
    });
    let session_bad_uri = start_session_server(
        format!("ws://127.0.0.1:{live_port}/bad path with spaces"),
        10_000_000,
    );
    let client_bad_uri =
        Client::connect(&session_bad_uri.origin, Credentials::none()).expect("connect");

    let push_bad = WebSocketPushSubscription::start(
        &client_bad_uri,
        &["Email"],
        WebSocketPushTimeouts::default(),
    );
    assert!(
        matches!(push_bad, Err(Error::Transport(ref m)) if m.contains("invalid websocket uri")),
        "expected invalid websocket uri on push start, got {push_bad:?}"
    );
    let conn_bad = WebSocketConnection::connect(&client_bad_uri);
    assert!(
        matches!(conn_bad, Err(Error::Transport(ref m)) if m.contains("invalid websocket uri")),
        "expected invalid websocket uri on connect, got {conn_bad:?}"
    );
}

#[test]
fn inbound_server_ping_unsolicited_state_change_idless_response_and_minimal_request_error() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ws listener");
    let ws_port = listener.local_addr().unwrap().port();
    let (pong_tx, pong_rx) = mpsc::channel::<Vec<u8>>();
    let stop = common::stop_flag();
    let s_stop = Arc::clone(&stop);

    let server = common::BoundedThread::spawn("ws-inbound-edges-srv", move || {
        if let Some(stream) = common::accept_bounded(&listener, &s_stop, Duration::from_secs(5)) {
            let mut ws = accept_jmap(stream);

            // 1. Send a server Ping and wait for the client's Pong reply.
            ws.send(tungstenite::Message::Ping(b"srv-ping".to_vec().into()))
                .unwrap();
            ws.flush().unwrap();
            if let Ok(tungstenite::Message::Pong(payload)) = ws.read() {
                let _ = pong_tx.send(payload.to_vec());
            }

            // 2. Read the client's request, skipping any extra Pong frame.
            let req_text = loop {
                match ws.read().expect("read request") {
                    tungstenite::Message::Text(text) => break text.to_string(),
                    tungstenite::Message::Pong(_) => continue,
                    other => panic!("unexpected frame before request: {other:?}"),
                }
            };
            let req_val: serde_json::Value = serde_json::from_str(&req_text).unwrap();
            let req_id = req_val["id"].as_str().unwrap().to_owned();

            // 3. Send an unsolicited StateChange (on_state_change is None), then an id-less
            //    Response (both id and requestId absent), then a minimal RequestError with
            //    neither status nor detail.
            let state_change = json!({
                "@type": "StateChange",
                "changed": {"acc1": {"Email": "s9"}}
            });
            ws.send(tungstenite::Message::Text(state_change.to_string().into()))
                .unwrap();
            let idless_resp = json!({
                "@type": "Response",
                "methodResponses": []
            });
            ws.send(tungstenite::Message::Text(idless_resp.to_string().into()))
                .unwrap();
            let minimal_err = json!({
                "@type": "RequestError",
                "id": req_id,
                "type": "urn:ietf:params:jmap:error:limit"
            });
            ws.send(tungstenite::Message::Text(minimal_err.to_string().into()))
                .unwrap();
            ws.flush().unwrap();

            let _ = ws.read();
        }
    });

    let session = start_session_server(format!("ws://127.0.0.1:{ws_port}/ws"), 10_000_000);
    let client = Client::connect(&session.origin, Credentials::none()).expect("connect");
    let conn = WebSocketConnection::connect(&client).expect("connect ws");

    let pong = pong_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("client must answer server Ping with Pong");
    assert_eq!(pong, b"srv-ping");

    let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .call("Core/echo", &json!({}), "c1")
        .unwrap();
    let err = conn.send_request(req);
    match err {
        Err(Error::Http {
            status,
            problem: Some(prob),
        }) => {
            assert_eq!(status, 400, "missing status must default to 400");
            assert_eq!(prob.status, None);
            assert_eq!(prob.detail, None);
            assert_eq!(prob.error_type, "urn:ietf:params:jmap:error:limit");
        }
        other => panic!("expected Error::Http(400) with minimal problem, got {other:?}"),
    }

    conn.close().expect("close");
    drop(conn);
    stop.store(true, Ordering::Release);
    server.finish_within(Duration::from_secs(5));
}

#[test]
fn close_with_outcome_handles_empty_close_interleaved_frame_reset_timeout_and_frame_limit() {
    // 1. Raw Close(None) frame (0x88 0x00) with no status code or reason.
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let server = common::BoundedThread::spawn("ws-close-none", move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut req_buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                req_buf.extend_from_slice(&chunk[..n]);
            }
            let req_text = String::from_utf8_lossy(&req_buf);
            let key = req_text
                .lines()
                .find_map(|line| {
                    let (n, v) = line.split_once(':')?;
                    n.eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_owned())
                })
                .unwrap();
            let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: jmap\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
            // Read client close frame, then send empty server Close frame (FIN=1, opcode=8, len=0).
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf);
            stream.write_all(&[0x88, 0x00]).unwrap();
            stream.flush().unwrap();
        });
        let session = start_session_server(format!("ws://127.0.0.1:{port}/ws"), 10_000_000);
        let client = Client::connect(&session.origin, Credentials::none()).unwrap();
        let conn = WebSocketConnection::connect(&client).unwrap();
        let outcome = conn.close_with_outcome().expect("close with empty frame");
        assert_eq!(
            outcome,
            CloseHandshakeOutcome::EchoedClose {
                code: None,
                reason: None,
            }
        );
        drop(conn);
        server.finish_within(Duration::from_secs(5));
    }

    // 2. Non-close frame arriving before echoed Close is skipped.
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let server = common::BoundedThread::spawn("ws-close-skip", move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut ws = accept_jmap(stream);
            let _ = ws.send(tungstenite::Message::Text("{}".into()));
            let _ = ws.flush();
            let _ = ws.read(); // reads client close and echoes Close(1000)
            let _ = ws.flush();
        });
        let session = start_session_server(format!("ws://127.0.0.1:{port}/ws"), 10_000_000);
        let client = Client::connect(&session.origin, Credentials::none()).unwrap();
        let conn = WebSocketConnection::connect(&client).unwrap();
        let outcome = conn
            .close_with_outcome()
            .expect("close skipping non-close frame");
        assert!(matches!(
            outcome,
            CloseHandshakeOutcome::EchoedClose {
                code: Some(1000),
                ..
            }
        ));
        drop(conn);
        server.finish_within(Duration::from_secs(5));
    }

    // 3. Peer sends more than 8 non-close frames after receiving the client's Close frame.
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server = common::BoundedThread::spawn("ws-close-flood", move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut raw = stream.try_clone().unwrap();
            let _ws = accept_jmap(stream);
            // Wait for the client's masked Close frame bytes (sent by close_with_outcome after
            // setting closed=true), then write 10 raw unmasked Text frames without a Close frame.
            let _ = raw.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0u8; 64];
            let _ = raw.read(&mut buf);
            for _ in 0..10 {
                if raw.write_all(&[0x81, 0x02, b'{', b'}']).is_err() {
                    break;
                }
            }
            let _ = raw.flush();
            let _ = done_rx.recv_timeout(Duration::from_secs(3));
        });
        let session = start_session_server(format!("ws://127.0.0.1:{port}/ws"), 10_000_000);
        let client = Client::connect(&session.origin, Credentials::none()).unwrap();
        let conn = WebSocketConnection::connect(&client).unwrap();
        let err = conn.close_with_outcome();
        let _ = done_tx.send(());
        assert!(
            matches!(err, Err(Error::Transport(ref m)) if m.contains("within 8 inbound frames")),
            "expected 8-frame limit error, got {err:?}"
        );
        drop(conn);
        server.finish_within(Duration::from_secs(5));
    }

    // 4. Silent peer triggers 2 s close handshake timeout.
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server = common::BoundedThread::spawn("ws-close-timeout", move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut raw = stream.try_clone().unwrap();
            let _ws = accept_jmap(stream);
            // Drain client close frame at TCP level without sending any reply.
            let mut buf = [0u8; 64];
            let _ = raw.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = raw.read(&mut buf);
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        });
        let session = start_session_server(format!("ws://127.0.0.1:{port}/ws"), 10_000_000);
        let client = Client::connect(&session.origin, Credentials::none()).unwrap();
        let conn = WebSocketConnection::connect(&client).unwrap();
        let err = conn.close_with_outcome();
        let _ = done_tx.send(());
        assert!(
            matches!(err, Err(Error::Transport(ref m)) if m.contains("timed out awaiting websocket close frame")),
            "expected close timeout error, got {err:?}"
        );
        drop(conn);
        server.finish_within(Duration::from_secs(5));
    }

    // 5. Dropping server socket with unread client Close bytes emits TCP RST (ResetWithoutCloseFrame).
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (sent_tx, sent_rx) = mpsc::channel::<()>();
        let server = common::BoundedThread::spawn("ws-close-rst", move || {
            let (stream, _) = listener.accept().expect("accept");
            let ws = accept_jmap(stream);
            // Wait until client has written its Close frame into our receive buffer,
            // then drop the socket unread so Linux sends TCP RST.
            let _ = sent_rx.recv_timeout(Duration::from_secs(2));
            thread::sleep(Duration::from_millis(50));
            drop(ws);
        });
        let session = start_session_server(format!("ws://127.0.0.1:{port}/ws"), 10_000_000);
        let client = Client::connect(&session.origin, Credentials::none()).unwrap();
        let conn = WebSocketConnection::connect(&client).unwrap();
        let _ = sent_tx.send(());
        let outcome = conn.close_with_outcome().expect("close with tcp rst");
        assert!(
            matches!(
                outcome,
                CloseHandshakeOutcome::ResetWithoutCloseFrame
                    | CloseHandshakeOutcome::EofWithoutCloseFrame
            ),
            "expected Reset or Eof outcome, got {outcome:?}"
        );
        drop(conn);
        server.finish_within(Duration::from_secs(5));
    }
}

#[test]
fn push_subscription_all_types_answers_server_ping_ignores_noise_and_zero_recv_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ws listener");
    let ws_port = listener.local_addr().unwrap().port();
    let (enable_tx, enable_rx) = mpsc::channel::<serde_json::Value>();
    let (pong_tx, pong_rx) = mpsc::channel::<Vec<u8>>();
    let stop = common::stop_flag();
    let s_stop = Arc::clone(&stop);

    let server = common::BoundedThread::spawn("ws-push-edges-srv", move || {
        if let Some(stream) = common::accept_bounded(&listener, &s_stop, Duration::from_secs(5)) {
            let mut ws = accept_jmap(stream);
            let enable_msg = ws.read().expect("read WebSocketPushEnable");
            let val: serde_json::Value =
                serde_json::from_str(enable_msg.to_text().unwrap()).unwrap();
            let _ = enable_tx.send(val);

            // Send a server Ping and expect Pong back.
            ws.send(tungstenite::Message::Ping(b"push-ping".to_vec().into()))
                .unwrap();
            ws.flush().unwrap();
            if let Ok(tungstenite::Message::Pong(payload)) = ws.read() {
                let _ = pong_tx.send(payload.to_vec());
            }

            // Send an unsolicited Response and an unknown JSON frame, then a valid StateChange.
            let noise_resp = json!({"@type": "Response", "id": "r1", "methodResponses": []});
            ws.send(tungstenite::Message::Text(noise_resp.to_string().into()))
                .unwrap();
            ws.send(tungstenite::Message::Text("{}".into())).unwrap();
            let push = json!({
                "@type": "StateChange",
                "changed": {"acc1": {"Email": "e42"}},
                "pushState": "ps-42"
            });
            ws.send(tungstenite::Message::Text(push.to_string().into()))
                .unwrap();
            ws.flush().unwrap();
            let _ = ws.read();
        }
    });

    let session = start_session_server(format!("ws://127.0.0.1:{ws_port}/ws"), 10_000_000);
    let client = Client::connect(&session.origin, Credentials::none()).expect("connect");

    // Empty types slice subscribes to all data types (omits dataTypes field).
    let mut sub = WebSocketPushSubscription::start(
        &client,
        &[],
        WebSocketPushTimeouts {
            connect: Duration::from_secs(2),
            ..WebSocketPushTimeouts::default()
        },
    )
    .expect("start push");

    // Zero timeout returns None immediately via `now >= deadline`.
    assert_eq!(sub.recv_timeout(Duration::ZERO), None);

    let enable_val = enable_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("server received WebSocketPushEnable");
    assert_eq!(enable_val["@type"], "WebSocketPushEnable");
    assert!(
        enable_val.get("dataTypes").is_none(),
        "empty types slice must omit dataTypes: {enable_val}"
    );

    let pong = pong_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("push subscription must reply Pong to server Ping");
    assert_eq!(pong, b"push-ping");

    let change = sub
        .recv_timeout(Duration::from_secs(3))
        .expect("receive StateChange after noise frames");
    assert!(change.changed.contains_key(&jmap_proto::Id::new("acc1")));
    assert_eq!(sub.push_state().as_deref(), Some("ps-42"));

    sub.stop();
    stop.store(true, Ordering::Release);
    server.finish_within(Duration::from_secs(5));
}

#[test]
fn immediate_server_ping_bundled_with_upgrade_gets_pong() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let (pong_tx, pong_rx) = mpsc::channel::<Vec<u8>>();
    let server = common::BoundedThread::spawn("ws-bundled-ping", move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
        let mut req_buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut chunk).expect("read upgrade request");
            assert!(n > 0, "unexpected eof during upgrade");
            req_buf.extend_from_slice(&chunk[..n]);
        }
        let req_text = String::from_utf8_lossy(&req_buf);
        let key = req_text
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| value.trim().to_owned())
            })
            .expect("Sec-WebSocket-Key header");
        let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
        // Bundle the 101 response and an unmasked server Ping (FIN=1, opcode=0x9, payload="hi")
        // in one write so tungstenite buffers the Ping during client_with_config.
        let mut response = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             Sec-WebSocket-Protocol: jmap\r\n\r\n"
        )
        .into_bytes();
        response.extend_from_slice(&[0x89, 0x02, b'h', b'i']);
        stream.write_all(&response).expect("write 101 + ping");
        stream.flush().expect("flush");

        // Read the client's masked Pong frame (FIN=1, opcode=0xA, MASK=1, len=2).
        let mut frame = [0u8; 8];
        if stream.read_exact(&mut frame).is_ok() {
            let opcode = frame[0] & 0x0F;
            let masked = (frame[1] & 0x80) != 0;
            let len = (frame[1] & 0x7F) as usize;
            if opcode == 0x0A && masked && len == 2 {
                let mask = &frame[2..6];
                let payload = vec![frame[6] ^ mask[0], frame[7] ^ mask[1]];
                let _ = pong_tx.send(payload);
            }
        }
    });

    let session = start_session_server(format!("ws://127.0.0.1:{port}/ws"), 10_000_000);
    let client = Client::connect(&session.origin, Credentials::none()).expect("connect");
    let conn = WebSocketConnection::connect(&client).expect("connect ws");

    let payload = pong_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("client must drain a Ping buffered during the 101 handshake and reply Pong");
    assert_eq!(payload, b"hi");
    drop(conn);
    server.finish_within(Duration::from_secs(5));
}

#[test]
fn cancel_while_request_write_is_blocked_returns_cancelled() {
    // Build the 8 MiB request before starting the server so constructing it
    // under sanitizers does not eat into the server's peek timeout. 8 MiB is
    // well above loopback TCP send+receive buffers so the write blocks when
    // the peer stops reading.
    let big_req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .call("Core/echo", &json!({"pad": "x".repeat(8 << 20)}), "c1")
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let (writing_tx, writing_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let server = common::BoundedThread::spawn("ws-cancel-mid-write", move || {
        let (stream, _) = listener.accept().expect("accept");
        let raw = stream.try_clone().unwrap();
        let _ws = accept_jmap(stream);
        // Wait until the client has actually started writing frame bytes into the TCP buffer,
        // without draining them so the client's write blocks in CountingWsStream::bounded.
        let _ = raw.set_read_timeout(Some(Duration::from_secs(10)));
        let mut byte = [0u8; 1];
        if raw.peek(&mut byte).is_ok() {
            let _ = writing_tx.send(());
        }
        let _ = done_rx.recv_timeout(Duration::from_secs(10));
    });

    let session = start_session_server(format!("ws://127.0.0.1:{port}/ws"), 50_000_000);
    let client = Client::connect(&session.origin, Credentials::none()).expect("connect");
    let conn = WebSocketConnection::connect_with_timeouts(
        &client,
        WebSocketTimeouts {
            connect: Duration::from_secs(3),
            request: Duration::from_secs(10),
        },
    )
    .expect("connect ws");

    let cancel = CancelFlag::new();
    let canceller = cancel.clone();
    let (cancelled_tx, cancelled_rx) = mpsc::channel::<Instant>();
    let cancel_thread = common::BoundedThread::spawn("ws-cancel-trigger", move || {
        writing_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("client started writing");
        thread::sleep(Duration::from_millis(30));
        let _ = cancelled_tx.send(Instant::now());
        canceller.cancel();
    });

    let result = {
        let _scope = CancelScope::install(&cancel);
        conn.send_request(big_req)
    };
    let finished_at = Instant::now();
    let _ = done_tx.send(());

    cancel_thread.finish_within(Duration::from_secs(5));
    drop(conn);
    server.finish_within(Duration::from_secs(5));

    assert!(
        matches!(result, Err(Error::Cancelled)),
        "cancel during blocked write must return Error::Cancelled, got {result:?}"
    );
    let cancelled_at = cancelled_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("cancel thread recorded cancel timestamp");
    let after_cancel = finished_at.saturating_duration_since(cancelled_at);
    assert!(
        after_cancel < Duration::from_secs(2),
        "cancel must end the blocked write promptly, took {after_cancel:?} after cancel"
    );
}
