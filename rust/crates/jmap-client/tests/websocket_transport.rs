// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for RFC 8887 JMAP over WebSocket transport in `jmap-client`.

#![cfg(feature = "websocket")]

mod common;

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use jmap_blocking::{Client, CloseHandshakeOutcome, Credentials, Error, WebSocketTimeouts};
use jmap_proto::request::Invocation;
use jmap_proto::websocket::WebSocketRequest;
use serde_json::json;
use tungstenite::Message;
use tungstenite::handshake::server::{Callback, Request, Response};

struct HeaderCapture {
    authorization: Option<String>,
    subprotocol: Option<String>,
}

struct TestWsServer {
    port: u16,
    running: Arc<AtomicBool>,
    header_capture: Arc<Mutex<Option<HeaderCapture>>>,
    server_thread: Option<common::BoundedThread<()>>,
}

impl TestWsServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(tungstenite::WebSocket<std::net::TcpStream>) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test ws listener");
        let port = listener.local_addr().unwrap().port();
        let running = Arc::new(AtomicBool::new(true));
        let header_capture = Arc::new(Mutex::new(None));

        let s_running = Arc::clone(&running);
        let s_capture = Arc::clone(&header_capture);

        let server_thread = common::BoundedThread::spawn("ws-transport-server", move || {
            listener
                .set_nonblocking(true)
                .expect("set nonblocking listener");
            while s_running.load(Ordering::Relaxed) {
                let stream = match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        stream
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };

                let capture_slot = Arc::clone(&s_capture);
                struct CaptureCallback(Arc<Mutex<Option<HeaderCapture>>>);
                impl Callback for CaptureCallback {
                    fn on_request(
                        self,
                        request: &Request,
                        response: Response,
                    ) -> Result<Response, tungstenite::handshake::server::ErrorResponse>
                    {
                        let auth = request
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let subproto = request
                            .headers()
                            .get("sec-websocket-protocol")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        *self.0.lock().unwrap() = Some(HeaderCapture {
                            authorization: auth,
                            subprotocol: subproto,
                        });
                        let mut resp = response;
                        resp.headers_mut().insert(
                            "Sec-WebSocket-Protocol",
                            tungstenite::http::HeaderValue::from_static("jmap"),
                        );
                        Ok(resp)
                    }
                }

                let ws = match tungstenite::accept_hdr(stream, CaptureCallback(capture_slot)) {
                    Ok(ws) => ws,
                    Err(_) => continue,
                };

                handler(ws);
            }
        });

        Self {
            port,
            running,
            header_capture,
            server_thread: Some(server_thread),
        }
    }

    fn ws_url(&self) -> String {
        format!("ws://127.0.0.1:{}/jmap/ws", self.port)
    }
}

impl Drop for TestWsServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.server_thread.take() {
            handle.finish_within(Duration::from_secs(5));
        }
    }
}

struct TestHttpServer {
    origin: String,
    running: Arc<AtomicBool>,
    handle: Option<common::BoundedThread<()>>,
}

impl TestHttpServer {
    fn origin(&self) -> &str {
        &self.origin
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.finish_within(Duration::from_secs(5));
        }
    }
}

fn start_session_server(ws_url: String, max_concurrent: Option<u64>) -> TestHttpServer {
    let server =
        Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind session http server"));
    let origin = format!("http://{}", server.server_addr());
    let running = Arc::new(AtomicBool::new(true));

    let s_server = Arc::clone(&server);
    let s_running = Arc::clone(&running);
    let s_ws_url = ws_url;
    let s_origin = origin.clone();

    let handle = common::BoundedThread::spawn("ws-transport-http", move || {
        while s_running.load(Ordering::Relaxed) {
            let request = match s_server.recv_timeout(Duration::from_millis(50)) {
                Ok(Some(req)) => req,
                Ok(None) => continue,
                Err(_) => break,
            };

            let mut capabilities = json!({
                "urn:ietf:params:jmap:core": {
                    "maxSizeUpload": 50000000,
                    "maxConcurrentUpload": 4,
                    "maxSizeRequest": 10000000,
                    "maxConcurrentRequests": max_concurrent.unwrap_or(4),
                    "maxCallsInRequest": 16,
                    "maxObjectsInGet": 500,
                    "maxObjectsInSet": 500,
                    "collationAlgorithms": ["i;ascii-numeric", "i;ascii-casemap", "i;unicode-casemap"]
                },
                "urn:ietf:params:jmap:websocket": {
                    "url": s_ws_url,
                    "supportsPush": true
                }
            });

            if max_concurrent.is_none() {
                capabilities["urn:ietf:params:jmap:core"]
                    .as_object_mut()
                    .unwrap()
                    .remove("maxConcurrentRequests");
            }

            let session = json!({
                "username": "tester@example.com",
                "apiUrl": format!("{s_origin}/api"),
                "downloadUrl": format!("{s_origin}/download/{{accountId}}/{{blobId}}/{{name}}"),
                "uploadUrl": format!("{s_origin}/upload/{{accountId}}"),
                "eventSourceUrl": format!("{s_origin}/eventsource/"),
                "state": "session-state-1",
                "accounts": {
                    "acc-1": {
                        "name": "tester@example.com",
                        "isPersonal": true,
                        "isReadOnly": false,
                        "accountCapabilities": {}
                    }
                },
                "primaryAccounts": {
                    "urn:ietf:params:jmap:core": "acc-1"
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
                body.as_slice(),
                Some(body.len()),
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

#[test]
fn websocket_handshake_subprotocol_and_credentials() {
    let ws_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            if msg.is_close() {
                break;
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(
        http_server.origin(),
        Credentials::bearer("secret-token-123"),
    )
    .unwrap();
    let conn = client.connect_websocket().expect("websocket connects");

    assert_eq!(conn.url(), ws_server.ws_url());
    assert!(conn.supports_push());

    // Give handshake headers a moment to be captured.
    thread::sleep(Duration::from_millis(50));
    let headers = ws_server.header_capture.lock().unwrap().take().unwrap();

    assert_eq!(headers.subprotocol.as_deref(), Some("jmap"));
    assert_eq!(
        headers.authorization.as_deref(),
        Some("Bearer secret-token-123")
    );

    conn.close().expect("clean close");
}

#[test]
fn websocket_request_response_matching_by_id_and_request_id() {
    let ws_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            match msg {
                Message::Text(text) => {
                    let req: serde_json::Value = serde_json::from_str(&text).unwrap();
                    let req_id = req["id"].as_str().unwrap().to_string();

                    // Send response with standard RFC 8887 requestId field.
                    let resp = json!({
                        "@type": "Response",
                        "requestId": req_id,
                        "methodResponses": [
                            ["Core/echo", {"echoed": req["methodCalls"][0][1]}, "c1"]
                        ]
                    });
                    ws.send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                        .unwrap();
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let conn = client.connect_websocket().expect("websocket connects");

    let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .with_id("req-alpha")
        .call("Core/echo", &json!({"hello": "jmap"}), "c1")
        .unwrap();

    let resp = conn.send_request(req).expect("request succeeds");
    assert_eq!(resp.id.as_deref(), Some("req-alpha"));
    assert_eq!(resp.method_responses.len(), 1);
    assert_eq!(resp.method_responses[0].name, "Core/echo");

    conn.close().expect("clean close");
}

#[test]
fn websocket_interleaved_concurrent_requests() {
    let ws_server = TestWsServer::start(|mut ws| {
        let mut queued_requests = Vec::new();
        while let Ok(msg) = ws.read() {
            match msg {
                Message::Text(text) => {
                    let req: serde_json::Value = serde_json::from_str(&text).unwrap();
                    queued_requests.push(req);
                    if queued_requests.len() == 2 {
                        // Respond to request 2 first, then request 1 (out of order).
                        for req in queued_requests.iter().rev() {
                            let req_id = req["id"].as_str().unwrap();
                            let resp = json!({
                                "@type": "Response",
                                "requestId": req_id,
                                "methodResponses": [
                                    ["Core/echo", {"id": req_id}, "c1"]
                                ]
                            });
                            ws.send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                                .unwrap();
                        }
                        queued_requests.clear();
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Arc::new(Client::connect(http_server.origin(), Credentials::none()).unwrap());
    let conn = Arc::new(client.connect_websocket().expect("websocket connects"));

    let conn1 = Arc::clone(&conn);
    let handle1 = common::BoundedThread::spawn("ws-concurrent-1", move || {
        let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
            .with_id("thread-1")
            .call("Core/echo", &json!({}), "c1")
            .unwrap();
        conn1.send_request(req).unwrap()
    });

    let conn2 = Arc::clone(&conn);
    let handle2 = common::BoundedThread::spawn("ws-concurrent-2", move || {
        let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
            .with_id("thread-2")
            .call("Core/echo", &json!({}), "c1")
            .unwrap();
        conn2.send_request(req).unwrap()
    });

    let res1 = handle1.join_timeout(Duration::from_secs(5));
    let res2 = handle2.join_timeout(Duration::from_secs(5));

    assert_eq!(res1.id.as_deref(), Some("thread-1"));
    assert_eq!(res2.id.as_deref(), Some("thread-2"));

    conn.close().expect("clean close");
}

#[test]
fn websocket_request_error_mapped_to_error_http() {
    let ws_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            if let Message::Text(text) = msg {
                let req: serde_json::Value = serde_json::from_str(&text).unwrap();
                let req_id = req["id"].as_str().unwrap();
                let err = json!({
                    "@type": "RequestError",
                    "requestId": req_id,
                    "type": "urn:ietf:params:jmap:error:notRequest",
                    "status": 400,
                    "detail": "Test request error"
                });
                ws.send(Message::Text(serde_json::to_string(&err).unwrap().into()))
                    .unwrap();
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let conn = client.connect_websocket().expect("websocket connects");

    let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .with_id("req-bad")
        .call("Core/echo", &json!({}), "c1")
        .unwrap();

    let err = conn.send_request(req).unwrap_err();
    match err {
        Error::Http { status, problem } => {
            assert_eq!(status, 400);
            let prob = problem.expect("problem details present");
            assert_eq!(prob.error_type, "urn:ietf:params:jmap:error:notRequest");
            assert_eq!(prob.detail.as_deref(), Some("Test request error"));
        }
        other => panic!("expected Error::Http, got: {other:?}"),
    }

    conn.close().expect("clean close");
}

#[test]
fn websocket_clean_close_and_subsequent_send_fails() {
    let ws_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            if let Message::Close(frame) = msg {
                let _ = ws.close(frame);
                break;
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let conn = client.connect_websocket().expect("websocket connects");

    assert!(!conn.is_closed());
    conn.close().expect("clean close succeeds");
    assert!(conn.is_closed());

    let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .with_id("post-close")
        .call("Core/echo", &json!({}), "c1")
        .unwrap();

    let err = conn.send_request(req).unwrap_err();
    assert!(matches!(err, Error::Transport(_)));
}

#[test]
fn websocket_shutdown_during_request_against_hostile_server_terminates_promptly() {
    let (req_sent_tx, req_sent_rx) = std::sync::mpsc::channel();

    let ws_server = TestWsServer::start(move |mut ws| {
        // Read the client's request frame
        if let Ok(_msg) = ws.read() {
            let _ = req_sent_tx.send(());
        }
        // Hostile server: never responds, never closes the connection,
        // even when close frames arrive from the client.
        while let Ok(_msg) = ws.read() {
            // Absorb frames without closing
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let conn = Arc::new(client.connect_websocket().expect("websocket connects"));

    let conn_clone = Arc::clone(&conn);
    let req_handle = common::BoundedThread::spawn("ws-req-in-flight", move || {
        let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
            .with_id("req-in-flight")
            .call("Core/echo", &json!({}), "c1")
            .unwrap();
        conn_clone.send_request(req)
    });

    // Wait for the request to reach the hostile server
    req_sent_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("hostile server must receive request");

    // Measure shutdown time while request is in flight
    let shutdown_start = std::time::Instant::now();
    conn.close().expect("close must succeed");
    let shutdown_duration = shutdown_start.elapsed();

    assert!(
        shutdown_duration < Duration::from_millis(250),
        "shutdown during in-flight request must terminate promptly, took {shutdown_duration:?}"
    );

    // The in-flight request must unblock and return an error promptly (not wait for 30s timeout)
    let req_res = req_handle.join_timeout(Duration::from_secs(5));
    assert!(
        matches!(req_res, Err(Error::Transport(_))),
        "in-flight request must fail with Error::Transport on shutdown, got: {req_res:?}"
    );

    // Further sends on the closed connection fail immediately
    let post_close_req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .with_id("post-close")
        .call("Core/echo", &json!({}), "c1")
        .unwrap();
    let post_err = conn.send_request(post_close_req).unwrap_err();
    assert!(matches!(post_err, Error::Transport(_)));

    // Dropping the connection joins the reader thread promptly
    let drop_start = std::time::Instant::now();
    drop(conn);
    let drop_duration = drop_start.elapsed();
    assert!(
        drop_duration < Duration::from_millis(250),
        "dropping connection must complete promptly, took {drop_duration:?}"
    );
}

#[test]
fn websocket_shutdown_during_request_against_ping_flood_server_terminates_promptly() {
    let (req_sent_tx, req_sent_rx) = std::sync::mpsc::channel();
    let server_running = Arc::new(AtomicBool::new(true));
    let s_running = Arc::clone(&server_running);

    let ws_server = TestWsServer::start(move |mut ws| {
        // Read the client's request frame
        if let Ok(_msg) = ws.read() {
            let _ = req_sent_tx.send(());
        }
        // Hostile server: floods pings and never responds or closes
        while s_running.load(Ordering::Relaxed) {
            let _ = ws.send(Message::Ping(vec![1, 2, 3].into()));
            thread::sleep(Duration::from_millis(2));
            if let Ok(msg) = ws.read()
                && msg.is_close()
            {
                // Hostile server ignores close frame and continues flooding
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let conn = Arc::new(client.connect_websocket().expect("websocket connects"));

    let conn_clone = Arc::clone(&conn);
    let req_handle = common::BoundedThread::spawn("ws-req-flood", move || {
        let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
            .with_id("req-in-flight-flood")
            .call("Core/echo", &json!({}), "c1")
            .unwrap();
        conn_clone.send_request(req)
    });

    // Wait for the request to reach the hostile server
    req_sent_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("hostile server must receive request");

    // Measure shutdown time while request is in flight under ping flood
    let shutdown_start = std::time::Instant::now();
    conn.close().expect("close must succeed");
    let shutdown_duration = shutdown_start.elapsed();

    assert!(
        shutdown_duration < Duration::from_millis(250),
        "shutdown during ping flood must terminate promptly, took {shutdown_duration:?}"
    );

    let req_res = req_handle.join_timeout(Duration::from_secs(5));
    assert!(
        matches!(req_res, Err(Error::Transport(_))),
        "in-flight request must fail with Error::Transport, got: {req_res:?}"
    );

    let drop_start = std::time::Instant::now();
    drop(conn);
    let drop_duration = drop_start.elapsed();
    assert!(
        drop_duration < Duration::from_millis(250),
        "dropping connection must complete promptly, took {drop_duration:?}"
    );

    server_running.store(false, Ordering::Relaxed);
}

#[test]
fn websocket_shutdown_during_request_with_slow_loris_frame_terminates_promptly() {
    use std::io::Write;

    struct StopOnDrop(Arc<AtomicBool>);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Relaxed);
        }
    }

    let (req_sent_tx, req_sent_rx) = std::sync::mpsc::channel();
    let (trickle_started_tx, trickle_started_rx) = std::sync::mpsc::channel();
    let server_running = Arc::new(AtomicBool::new(true));
    let s_running = Arc::clone(&server_running);

    let ws_server = TestWsServer::start(move |mut ws| {
        if let Ok(_msg) = ws.read() {
            let _ = req_sent_tx.send(());
        }
        // Write an unmasked RFC 6455 text frame header declaring 4096 bytes,
        // then trickle 1 byte every 5 ms (faster than the 20 ms socket read
        // timeout) so the client reader thread stays inside tungstenite::read()
        // holding the websocket mutex.
        let stream = ws.get_mut();
        let header: [u8; 4] = [0x81, 0x7E, 0x10, 0x00];
        if stream.write_all(&header).is_err() || stream.flush().is_err() {
            return;
        }
        for i in 0..360u32 {
            if !s_running.load(Ordering::Relaxed) {
                break;
            }
            if stream.write_all(b" ").is_err() {
                break;
            }
            if i == 10 {
                let _ = trickle_started_tx.send(());
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    // Declare after `ws_server` so it drops first and wakes the handler loop.
    let _stop_guard = StopOnDrop(Arc::clone(&server_running));

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(5),
        request: Duration::from_secs(5),
    };
    let conn = Arc::new(
        client
            .connect_websocket_with_timeouts(timeouts)
            .expect("websocket connects"),
    );

    let conn_clone = Arc::clone(&conn);
    let req_handle = common::BoundedThread::spawn("ws-req-slow-loris", move || {
        let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
            .with_id("req-slow-loris")
            .call("Core/echo", &json!({}), "c1")
            .unwrap();
        conn_clone.send_request(req)
    });

    req_sent_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("hostile server must receive request");
    trickle_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("hostile server must start trickling frame");

    let shutdown_start = std::time::Instant::now();
    conn.close().expect("close must succeed");
    let shutdown_duration = shutdown_start.elapsed();
    assert!(
        shutdown_duration < Duration::from_millis(500),
        "shutdown during slow-loris frame must finish promptly, took {shutdown_duration:?}"
    );

    let req_res = req_handle.join_timeout(Duration::from_secs(5));
    assert!(
        matches!(req_res, Err(Error::Transport(_))),
        "in-flight request must fail with Error::Transport on shutdown, got: {req_res:?}"
    );

    let drop_start = std::time::Instant::now();
    drop(conn);
    let drop_duration = drop_start.elapsed();
    assert!(
        drop_duration < Duration::from_millis(250),
        "dropping connection after slow-loris shutdown must complete promptly, took {drop_duration:?}"
    );
}

#[test]
fn websocket_shutdown_during_request_with_stalled_peer_terminates_promptly() {
    struct StopOnDrop(Arc<AtomicBool>);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Relaxed);
        }
    }

    let (req_sent_tx, req_sent_rx) = std::sync::mpsc::channel();
    let server_running = Arc::new(AtomicBool::new(true));
    let s_running = Arc::clone(&server_running);

    let ws_server = TestWsServer::start(move |mut ws| {
        // Read the first request so it is genuinely in flight, then stop
        // reading from TCP altogether while keeping the socket open so the
        // client's kernel send buffer fills up and blocks outbound writes.
        if let Ok(_msg) = ws.read() {
            let _ = req_sent_tx.send(());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while s_running.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    });
    // Declare after `ws_server` so it drops first and wakes the handler loop.
    let _stop_guard = StopOnDrop(Arc::clone(&server_running));

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(3),
        request: Duration::from_secs(3),
    };
    let conn = Arc::new(
        client
            .connect_websocket_with_timeouts(timeouts)
            .expect("websocket connects"),
    );

    let conn_req = Arc::clone(&conn);
    let req_handle = common::BoundedThread::spawn("ws-req-stalled-peer", move || {
        let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
            .with_id("req-stalled-peer")
            .call("Core/echo", &json!({}), "c1")
            .unwrap();
        conn_req.send_request(req)
    });

    req_sent_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("hostile server must receive initial request");

    // Fill the kernel TCP send buffer until an outbound write blocks inside
    // the websocket lock.
    let writes_completed = Arc::new(AtomicUsize::new(0));
    let w_done = Arc::clone(&writes_completed);
    let conn_writer = Arc::clone(&conn);
    let writer_handle = common::BoundedThread::spawn("ws-stalled-writer", move || {
        let chunk = "x".repeat(64 * 1024);
        for _ in 0..1024 {
            if conn_writer.enable_push(None, Some(&chunk)).is_err() {
                break;
            }
            w_done.fetch_add(1, Ordering::SeqCst);
        }
    });

    // Wait until the writer thread stalls (no write completes for 80 ms).
    let stall_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut last_count = writes_completed.load(Ordering::SeqCst);
    let mut stalled_since = std::time::Instant::now();
    loop {
        thread::sleep(Duration::from_millis(10));
        let now_count = writes_completed.load(Ordering::SeqCst);
        if now_count != last_count {
            last_count = now_count;
            stalled_since = std::time::Instant::now();
        } else if now_count > 0 && stalled_since.elapsed() >= Duration::from_millis(80) {
            break;
        }
        assert!(
            std::time::Instant::now() < stall_deadline,
            "writer thread never stalled on full TCP send buffer (writes={now_count})"
        );
    }

    let shutdown_start = std::time::Instant::now();
    conn.close().expect("close must succeed");
    let shutdown_duration = shutdown_start.elapsed();
    assert!(
        shutdown_duration < Duration::from_millis(500),
        "shutdown during stalled TCP write must finish promptly, took {shutdown_duration:?}"
    );

    let req_res = req_handle.join_timeout(Duration::from_secs(5));
    assert!(
        matches!(req_res, Err(Error::Transport(_))),
        "in-flight request must fail with Error::Transport on shutdown, got: {req_res:?}"
    );
    writer_handle.join_timeout(Duration::from_secs(5));

    let drop_start = std::time::Instant::now();
    drop(conn);
    let drop_duration = drop_start.elapsed();
    assert!(
        drop_duration < Duration::from_millis(250),
        "dropping connection after stalled write must complete promptly, took {drop_duration:?}"
    );
}

#[test]
fn websocket_call_convenience_method() {
    let ws_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            if let Message::Text(text) = msg {
                let req: serde_json::Value = serde_json::from_str(&text).unwrap();
                let req_id = req["id"].as_str().unwrap();
                let resp = json!({
                    "@type": "Response",
                    "requestId": req_id,
                    "methodResponses": [
                        ["Core/echo", {"status": "ok"}, "c1"]
                    ]
                });
                ws.send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                    .unwrap();
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let conn = client.connect_websocket().expect("websocket connects");

    let responses = conn
        .call(
            ["urn:ietf:params:jmap:core"],
            [Invocation::new("Core/echo", &json!({"test": 1}), "c1").unwrap()],
        )
        .expect("call succeeds");

    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0].name, "Core/echo");
    assert_eq!(responses[0].call_id, "c1");

    conn.close().expect("clean close");
}

#[test]
fn websocket_rebases_origin() {
    let _ws_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            if msg.is_close() {
                break;
            }
        }
    });

    // The session advertises a public origin wss://mail.example.internal:8443/jmap/ws.
    // Rebasing against the local test origin should rewrite the URL to ws://127.0.0.1:<port>/jmap/ws.
    let http_server =
        start_session_server("wss://mail.example.internal:8443/jmap/ws".into(), Some(4));
    let client = Client::builder()
        .rebase_urls_to_origin(true)
        .connect(http_server.origin(), Credentials::none())
        .unwrap();

    // Rebased URL starts with ws://127.0.0.1:<port>
    let session = client.session();
    let cap = &session.capabilities["urn:ietf:params:jmap:websocket"];
    assert_eq!(cap["url"], "wss://mail.example.internal:8443/jmap/ws");
}

#[test]
fn websocket_honours_concurrency_limit() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_observed = Arc::new(AtomicUsize::new(0));

    let s_in_flight = Arc::clone(&in_flight);
    let s_max_observed = Arc::clone(&max_observed);

    let ws_server = TestWsServer::start(move |mut ws| {
        while let Ok(msg) = ws.read() {
            if let Message::Text(text) = msg {
                let current = s_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                s_max_observed.fetch_max(current, Ordering::SeqCst);

                // Small delay to allow concurrent calls to pile up.
                thread::sleep(Duration::from_millis(50));

                let req: serde_json::Value = serde_json::from_str(&text).unwrap();
                let req_id = req["id"].as_str().unwrap();
                let resp = json!({
                    "@type": "Response",
                    "requestId": req_id,
                    "methodResponses": [
                        ["Core/echo", {}, "c1"]
                    ]
                });
                s_in_flight.fetch_sub(1, Ordering::SeqCst);
                ws.send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                    .unwrap();
            }
        }
    });

    // Configure maxConcurrentRequests: 2 in session.
    let http_server = start_session_server(ws_server.ws_url(), Some(2));
    let client = Arc::new(Client::connect(http_server.origin(), Credentials::none()).unwrap());
    let conn = Arc::new(client.connect_websocket().expect("websocket connects"));

    let mut handles = Vec::new();
    for i in 0..4 {
        let conn_clone = Arc::clone(&conn);
        handles.push(common::BoundedThread::spawn("ws-conc-worker", move || {
            let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
                .with_id(format!("conc-{i}"))
                .call("Core/echo", &json!({}), "c1")
                .unwrap();
            conn_clone.send_request(req).unwrap()
        }));
    }

    for handle in handles {
        handle.join_timeout(Duration::from_secs(10));
    }

    // Never exceed maxConcurrentRequests (2).
    assert!(max_observed.load(Ordering::SeqCst) <= 2);

    conn.close().expect("clean close");
}

#[test]
fn websocket_request_error_without_request_id_resolves_sole_pending_request() {
    let ws_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            match msg {
                Message::Text(_) => {
                    // Stalwart 1.1.1 omits requestId on RequestError frames.
                    let err = json!({
                        "@type": "RequestError",
                        "type": "urn:ietf:params:jmap:error:notRequest",
                        "status": 400,
                        "detail": "Unknown capability"
                    });
                    ws.send(Message::Text(serde_json::to_string(&err).unwrap().into()))
                        .unwrap();
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(5),
        request: Duration::from_millis(500),
    };
    let conn = client
        .connect_websocket_with_timeouts(timeouts)
        .expect("websocket connects");

    let req = WebSocketRequest::new(["urn:ietf:params:jmap:core", "urn:example:unknown"])
        .with_id("req-missing-id")
        .call("Core/echo", &json!({}), "c1")
        .unwrap();

    let err = conn.send_request(req).unwrap_err();
    match err {
        Error::Http { status, problem } => {
            assert_eq!(status, 400);
            let prob = problem.expect("problem details present");
            assert_eq!(prob.error_type, "urn:ietf:params:jmap:error:notRequest");
            assert_eq!(prob.detail.as_deref(), Some("Unknown capability"));
        }
        other => panic!("expected Error::Http, got: {other:?}"),
    }

    conn.close().expect("clean close");
}

#[test]
fn websocket_limit_request_error_without_request_id_resolves_sole_pending_request() {
    let ws_server = TestWsServer::start(|mut ws| {
        let mut first = true;
        while let Ok(msg) = ws.read() {
            match msg {
                Message::Text(text) => {
                    if first {
                        first = false;
                        // Stalwart 1.1.1 omits requestId on RequestError frames when
                        // maxCallsInRequest is exceeded (STALWART-RFC-FINDINGS.md Finding 29).
                        let err = json!({
                            "@type": "RequestError",
                            "type": "urn:ietf:params:jmap:error:limit",
                            "status": 400,
                            "limit": "maxCallsInRequest",
                            "detail": "The request exceeds the maximum number of calls in a single request"
                        });
                        ws.send(Message::Text(serde_json::to_string(&err).unwrap().into()))
                            .unwrap();
                    } else {
                        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
                        let req_id = parsed.get("id").and_then(|v| v.as_str()).unwrap_or("req-1");
                        let resp = json!({
                            "@type": "Response",
                            "requestId": req_id,
                            "methodResponses": [["Core/echo", {"status": "ok"}, "c1"]]
                        });
                        ws.send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                            .unwrap();
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let http_server = start_session_server(ws_server.ws_url(), Some(4));
    let client = Client::connect(http_server.origin(), Credentials::none()).unwrap();
    let timeouts = WebSocketTimeouts {
        connect: Duration::from_secs(5),
        request: Duration::from_millis(500),
    };
    let conn = client
        .connect_websocket_with_timeouts(timeouts)
        .expect("websocket connects");

    let mut req =
        WebSocketRequest::new(["urn:ietf:params:jmap:core"]).with_id("req-limit-missing-id");
    for i in 0..5 {
        req = req.call("Core/echo", &json!({}), format!("c{i}")).unwrap();
    }

    let err = conn.send_request(req).unwrap_err();
    match err {
        Error::Http { status, problem } => {
            assert_eq!(status, 400);
            let prob = problem.expect("problem details present");
            assert_eq!(prob.error_type, "urn:ietf:params:jmap:error:limit");
            assert_eq!(
                prob.detail.as_deref(),
                Some("The request exceeds the maximum number of calls in a single request")
            );
            assert_eq!(
                prob.extra.get("limit").and_then(|v| v.as_str()),
                Some("maxCallsInRequest")
            );
        }
        other => panic!("expected Error::Http, got: {other:?}"),
    }

    // Connection remains open and subsequent request succeeds.
    let single = WebSocketRequest::new(["urn:ietf:params:jmap:core"])
        .with_id("req-valid-after-limit")
        .call("Core/echo", &json!({"test": true}), "c1")
        .unwrap();
    let resp = conn
        .send_request(single)
        .expect("subsequent request succeeds");
    assert_eq!(resp.id.as_deref(), Some("req-valid-after-limit"));
    assert_eq!(resp.method_responses.len(), 1);

    conn.close().expect("clean close");
}

#[test]
fn websocket_close_with_outcome_distinguishes_echoed_close_and_eof() {
    // (a) Server echoes Close(1000) per RFC 6455 Section 5.5.1.
    let echo_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            if let Message::Close(frame) = msg {
                let _ = ws.close(frame);
                break;
            }
        }
    });
    let http_echo = start_session_server(echo_server.ws_url(), Some(4));
    let client_echo = Client::connect(http_echo.origin(), Credentials::none()).unwrap();
    let conn_echo = client_echo
        .connect_websocket()
        .expect("websocket connects to echo server");
    let outcome_echo = conn_echo
        .close_with_outcome()
        .expect("close handshake with echo succeeds");
    assert!(
        matches!(
            outcome_echo,
            CloseHandshakeOutcome::EchoedClose {
                code: Some(1000),
                ..
            }
        ),
        "expected EchoedClose with code 1000, got: {outcome_echo:?}"
    );
    assert!(conn_echo.is_closed());

    // (b) Server drops TCP stream with EOF without sending a Close frame (Stalwart 1.1.1).
    let eof_server = TestWsServer::start(|mut ws| {
        while let Ok(msg) = ws.read() {
            if let Message::Close(_) = msg {
                // Drop ws immediately without flushing tungstenite's queued close reply.
                break;
            }
        }
    });
    let http_eof = start_session_server(eof_server.ws_url(), Some(4));
    let client_eof = Client::connect(http_eof.origin(), Credentials::none()).unwrap();
    let conn_eof = client_eof
        .connect_websocket()
        .expect("websocket connects to eof server");
    let outcome_eof = conn_eof
        .close_with_outcome()
        .expect("close handshake with eof succeeds");
    assert_eq!(outcome_eof, CloseHandshakeOutcome::EofWithoutCloseFrame);
    assert!(conn_eof.is_closed());
}

/// Refuses `count` requests with each `status` in `limits`, then answers each method call.
/// It answers the requests with the status 200 too.
fn refusing_ws_server(limits: &[(u16, usize)]) -> (TestWsServer, Arc<AtomicUsize>) {
    let statuses: Vec<u16> = limits
        .iter()
        .flat_map(|&(status, count)| std::iter::repeat_n(status, count))
        .collect();
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = TestWsServer::start(move |mut ws| {
        while let Ok(message) = ws.read() {
            let Message::Text(text) = message else {
                continue;
            };
            let request: serde_json::Value = serde_json::from_str(&text).unwrap();
            let number = seen.fetch_add(1, Ordering::SeqCst);
            let answer = if let Some(status) = statuses.get(number).filter(|&&status| status != 200)
            {
                json!({
                    "@type": "RequestError",
                    "requestId": request["id"],
                    "type": "urn:ietf:params:jmap:error:limit",
                    "status": status,
                    "limit": "maxConcurrentRequests",
                })
            } else {
                json!({
                    "@type": "Response",
                    "requestId": request["id"],
                    "sessionState": "session-state-1",
                    "methodResponses": request["methodCalls"],
                })
            };
            if ws.send(Message::Text(answer.to_string().into())).is_err() {
                break;
            }
        }
    });
    (server, requests)
}

fn send_over_websocket(server: &TestWsServer, method: &str) -> Result<serde_json::Value, Error> {
    let http = start_session_server(server.ws_url(), Some(4));
    let client = Client::connect(http.origin(), Credentials::none()).unwrap();
    client.single_call(&["urn:ietf:params:jmap:core"], method, &json!({"a": 1}))
}

#[test]
fn a_write_over_the_websocket_goes_out_again_when_the_server_was_busy() {
    let (server, requests) = refusing_ws_server(&[(400, 4)]);

    let answer = send_over_websocket(&server, "Example/set").expect("the write goes out again");

    assert_eq!(answer, json!({"a": 1}));
    assert_eq!(requests.load(Ordering::SeqCst), 5);
}

#[test]
fn a_429_over_the_websocket_repeats_a_read_but_not_a_write() {
    let (server, requests) = refusing_ws_server(&[(400, 3), (429, 1)]);
    send_over_websocket(&server, "Example/get").expect("the read goes out again");
    assert_eq!(requests.load(Ordering::SeqCst), 5);

    let (server, requests) = refusing_ws_server(&[(429, 1)]);
    let error = send_over_websocket(&server, "Example/set").unwrap_err();
    assert!(matches!(error, Error::RateLimited { .. }), "got {error:?}");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[test]
fn an_answer_over_the_websocket_ends_the_pause_for_a_busy_server() {
    let (server, requests) = refusing_ws_server(&[(400, 8), (200, 1), (400, 1)]);
    let http = start_session_server(server.ws_url(), Some(4));
    let client = Client::connect(http.origin(), Credentials::none()).unwrap();
    let send = || {
        let arguments = json!({"a": 1});
        client.single_call(&["urn:ietf:params:jmap:core"], "Example/set", &arguments)
    };

    send().expect_err("the server stays busy");
    send().expect("the server answers");
    send().expect("one refusal after an answer needs only a short wait");
    assert_eq!(requests.load(Ordering::SeqCst), 11);
}
