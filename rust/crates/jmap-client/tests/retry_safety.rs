// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic retry, backoff, cancellation, and fallback safety tests for `jmap-blocking`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::transport::{HttpMethod, HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{CancelFlag, Client, Credentials, Error};
use jmap_mock::MockServer;
use jmap_proto::Id;
use serde_json::{Value, json};

const CORE: &str = "urn:ietf:params:jmap:core";
const MAIL: &str = "urn:ietf:params:jmap:mail";

struct ScriptedTransport {
    session_body: Vec<u8>,
    session_429s: AtomicUsize,
    download_429s: AtomicUsize,
    session_calls: AtomicUsize,
    download_calls: AtomicUsize,
    api_calls: AtomicUsize,
    retry_after: Option<u64>,
    method_limit_on_api: bool,
    on_retry_sleep_cancel: Option<CancelFlag>,
}

impl ScriptedTransport {
    fn new(session_body: Vec<u8>) -> Self {
        Self {
            session_body,
            session_429s: AtomicUsize::new(0),
            download_429s: AtomicUsize::new(0),
            session_calls: AtomicUsize::new(0),
            download_calls: AtomicUsize::new(0),
            api_calls: AtomicUsize::new(0),
            retry_after: None,
            method_limit_on_api: false,
            on_retry_sleep_cancel: None,
        }
    }
}

#[derive(Clone)]
struct SharedTransport(Arc<ScriptedTransport>);

impl Transport for SharedTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let this = &self.0;
        if request.cancel.is_some_and(CancelFlag::is_cancelled) {
            return Err(TransportError::Cancelled);
        }
        if request.url.ends_with("/.well-known/jmap") {
            this.session_calls.fetch_add(1, Ordering::SeqCst);
            let remaining = this.session_429s.load(Ordering::SeqCst);
            if remaining > 0
                && this
                    .session_429s
                    .compare_exchange(remaining, remaining - 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                if let Some(secs) = this.retry_after {
                    jmap_blocking::transport::set_observed_retry_after(Some(Duration::from_secs(
                        secs,
                    )));
                }
                if let Some(flag) = &this.on_retry_sleep_cancel {
                    let flag = flag.clone();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(40));
                        flag.cancel();
                    });
                }
                return Ok(HttpResponse {
                    status: 429,
                    content_type: Some("application/problem+json".into()),
                    body: serde_json::to_vec(&json!({
                        "type": "urn:ietf:params:jmap:error:limit",
                        "status": 429
                    }))
                    .unwrap(),
                    final_url: request.url.to_owned(),
                });
            }
            return Ok(HttpResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: this.session_body.clone(),
                final_url: request.url.to_owned(),
            });
        }
        if request.url.contains("/download/") {
            this.download_calls.fetch_add(1, Ordering::SeqCst);
            let remaining = this.download_429s.load(Ordering::SeqCst);
            if remaining > 0
                && this
                    .download_429s
                    .compare_exchange(remaining, remaining - 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                if let Some(secs) = this.retry_after {
                    jmap_blocking::transport::set_observed_retry_after(Some(Duration::from_secs(
                        secs,
                    )));
                }
                if let Some(flag) = &this.on_retry_sleep_cancel {
                    let flag = flag.clone();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(40));
                        flag.cancel();
                    });
                }
                return Ok(HttpResponse {
                    status: 429,
                    content_type: Some("application/problem+json".into()),
                    body: serde_json::to_vec(&json!({
                        "type": "urn:ietf:params:jmap:error:limit",
                        "status": 429
                    }))
                    .unwrap(),
                    final_url: request.url.to_owned(),
                });
            }
            return Ok(HttpResponse {
                status: 200,
                content_type: Some("application/octet-stream".into()),
                body: b"blob-bytes".to_vec(),
                final_url: request.url.to_owned(),
            });
        }
        assert_eq!(request.method, HttpMethod::Post);
        this.api_calls.fetch_add(1, Ordering::SeqCst);
        let parsed: Value = serde_json::from_slice(request.body.unwrap_or(b"{}")).unwrap();
        let call_id = parsed["methodCalls"][0][2].as_str().unwrap_or("c0");
        if this.method_limit_on_api {
            let mut err_obj = json!({ "type": "limit" });
            if let Some(secs) = this.retry_after {
                err_obj["retryAfter"] = json!(secs);
            }
            let body = serde_json::to_vec(&json!({
                "sessionState": "s1",
                "methodResponses": [["error", err_obj, call_id]]
            }))
            .unwrap();
            return Ok(HttpResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body,
                final_url: request.url.to_owned(),
            });
        }
        unreachable!("unexpected request to {}", request.url);
    }
}

fn minimal_session_json(origin: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "username": "user@example.test",
        "apiUrl": format!("{origin}/api"),
        "downloadUrl": format!("{origin}/download/{{accountId}}/{{blobId}}/{{name}}?accept={{type}}"),
        "uploadUrl": format!("{origin}/upload/{{accountId}}"),
        "eventSourceUrl": format!("{origin}/events"),
        "state": "s1",
        "accounts": {
            "a1": {
                "name": "user",
                "isPersonal": true,
                "isReadOnly": false,
                "accountCapabilities": {
                    MAIL: {}
                }
            }
        },
        "primaryAccounts": {
            CORE: "a1",
            MAIL: "a1"
        },
        "capabilities": {
            CORE: {
                "maxSizeUpload": 50000000,
                "maxConcurrentUpload": 4,
                "maxSizeRequest": 50000000,
                "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16,
                "maxObjectsInGet": 500,
                "maxObjectsInSet": 500,
                "collationAlgorithms": []
            },
            MAIL: {}
        }
    }))
    .unwrap()
}

#[test]
fn non_idempotent_method_level_limit_never_retries() {
    let origin = "https://jmap.example.test";
    let mut transport = ScriptedTransport::new(minimal_session_json(origin));
    transport.method_limit_on_api = true;
    transport.retry_after = Some(3);
    let transport = Arc::new(transport);

    let client = Client::builder()
        .transport(SharedTransport(Arc::clone(&transport)))
        .max_rate_limit_retries(4)
        .max_retry_after(Duration::from_millis(20))
        .connect(origin, Credentials::none())
        .expect("connect");

    let err = client
        .single_call(&[CORE, MAIL], "Email/set", &json!({ "accountId": "a1" }))
        .expect_err("non-idempotent method limit must not succeed");

    match err {
        Error::RateLimited {
            retry_after,
            method,
            ..
        } => {
            assert_eq!(retry_after, Some(Duration::from_secs(3)));
            assert_eq!(method.as_deref(), Some("Email/set"));
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
    assert_eq!(
        transport.api_calls.load(Ordering::SeqCst),
        1,
        "non-idempotent method-level limit must never retry"
    );
}

#[test]
fn session_refresh_and_blob_download_429_exhaustion_and_cancel() {
    let origin = "https://jmap.example.test";
    let mut transport = ScriptedTransport::new(minimal_session_json(origin));
    transport.retry_after = Some(0);
    let transport = Arc::new(transport);

    let client = Client::builder()
        .transport(SharedTransport(Arc::clone(&transport)))
        .max_rate_limit_retries(3)
        .max_retry_after(Duration::from_millis(50))
        .connect(origin, Credentials::none())
        .expect("connect");

    // Exhaust refresh_session retries.
    transport.session_calls.store(0, Ordering::SeqCst);
    transport.session_429s.store(10, Ordering::SeqCst);
    let err = client
        .refresh_session()
        .expect_err("exhausted session 429 must fail");
    assert!(matches!(err, Error::RateLimited { .. }), "{err:?}");
    assert_eq!(
        transport.session_calls.load(Ordering::SeqCst),
        3,
        "refresh_session must stop after max_rate_limit_retries attempts"
    );

    // Exhaust download_blob retries.
    transport.download_calls.store(0, Ordering::SeqCst);
    transport.download_429s.store(10, Ordering::SeqCst);
    let err = client
        .download_blob(&Id::new("a1"), &Id::new("b1"), "msg.eml", 1024)
        .expect_err("exhausted download 429 must fail");
    assert!(matches!(err, Error::RateLimited { .. }), "{err:?}");
    assert_eq!(
        transport.download_calls.load(Ordering::SeqCst),
        3,
        "download_blob must stop after max_rate_limit_retries attempts"
    );

    // Cancel during download_blob backoff aborts promptly.
    let cancel = CancelFlag::new();
    let mut cancel_transport = ScriptedTransport::new(minimal_session_json(origin));
    cancel_transport.retry_after = Some(30);
    cancel_transport.download_429s.store(3, Ordering::SeqCst);
    cancel_transport.on_retry_sleep_cancel = Some(cancel.clone());
    let cancel_transport = Arc::new(cancel_transport);

    let client = Client::builder()
        .transport(SharedTransport(Arc::clone(&cancel_transport)))
        .cancel_flag(cancel)
        .max_rate_limit_retries(3)
        .max_retry_after(Duration::from_secs(30))
        .connect(origin, Credentials::none())
        .expect("connect");

    let start = Instant::now();
    let err = client
        .download_blob(&Id::new("a1"), &Id::new("b1"), "msg.eml", 1024)
        .expect_err("cancelled download backoff must return Cancelled");
    assert!(matches!(err, Error::Cancelled), "{err:?}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "cancellation during download_blob backoff took {:?}",
        start.elapsed()
    );
    assert_eq!(
        cancel_transport.download_calls.load(Ordering::SeqCst),
        1,
        "cancelled download must not issue a second attempt"
    );
}

#[test]
fn mock_server_still_reachable_for_non_ws_builds() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
    assert_eq!(
        client.echo(json!({"ok": true})).unwrap(),
        json!({"ok": true})
    );
}

#[cfg(feature = "websocket")]
mod ws_tests {
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use jmap_blocking::{
        CancelFlag, Client, Credentials, Error, TransportMode, WebSocketTimeouts,
        WebSocketTransportConfig,
    };
    use jmap_proto::Id;
    use jmap_proto::request::Request;
    use serde_json::{Value, json};

    use super::{CORE, MAIL};

    #[allow(clippy::result_large_err)]
    fn accept_jmap(stream: TcpStream) -> Option<tungstenite::WebSocket<TcpStream>> {
        use tungstenite::handshake::server::{ErrorResponse, Request, Response};
        tungstenite::accept_hdr(stream, |_: &Request, mut response: Response| {
            response
                .headers_mut()
                .insert("sec-websocket-protocol", "jmap".parse().unwrap());
            Ok::<_, ErrorResponse>(response)
        })
        .ok()
    }

    struct LocalHttpServer {
        origin: String,
        stop: Arc<AtomicBool>,
        api_calls: Arc<AtomicUsize>,
    }

    impl LocalHttpServer {
        fn start<F>(ws_url: String, custom_http: F) -> Self
        where
            F: Fn(
                    &tiny_http::Request,
                    &str,
                ) -> Option<tiny_http::Response<std::io::Cursor<Vec<u8>>>>
                + Send
                + Sync
                + 'static,
        {
            let server = tiny_http::Server::http("127.0.0.1:0").expect("bind http");
            let origin = format!("http://{}", server.server_addr());
            let stop = Arc::new(AtomicBool::new(false));
            let api_calls = Arc::new(AtomicUsize::new(0));

            let o = origin.clone();
            let stop_c = Arc::clone(&stop);
            let api_c = Arc::clone(&api_calls);
            thread::spawn(move || {
                while !stop_c.load(Ordering::Relaxed) {
                    let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(50)) else {
                        continue;
                    };
                    let url = request.url().to_owned();
                    if let Some(resp) = custom_http(&request, &o) {
                        let _ = request.respond(resp);
                        continue;
                    }
                    if url == "/.well-known/jmap" {
                        let session = json!({
                            "username": "user@example.test",
                            "apiUrl": format!("{o}/api"),
                            "downloadUrl": format!("{o}/download/{{accountId}}/{{blobId}}/{{name}}?accept={{type}}"),
                            "uploadUrl": format!("{o}/upload/{{accountId}}"),
                            "eventSourceUrl": "",
                            "state": "s1",
                            "accounts": {
                                "a1": {
                                    "name": "user",
                                    "isPersonal": true,
                                    "isReadOnly": false,
                                    "accountCapabilities": { MAIL: {} }
                                }
                            },
                            "primaryAccounts": { CORE: "a1", MAIL: "a1" },
                            "capabilities": {
                                CORE: {
                                    "maxSizeUpload": 50000000,
                                    "maxConcurrentUpload": 4,
                                    "maxSizeRequest": 50000000,
                                    "maxConcurrentRequests": 4,
                                    "maxCallsInRequest": 16,
                                    "maxObjectsInGet": 500,
                                    "maxObjectsInSet": 500,
                                    "collationAlgorithms": []
                                },
                                MAIL: {},
                                "urn:ietf:params:jmap:websocket": {
                                    "url": ws_url,
                                    "supportsPush": true
                                }
                            }
                        });
                        let header = tiny_http::Header::from_bytes(
                            &b"Content-Type"[..],
                            &b"application/json"[..],
                        )
                        .unwrap();
                        let _ = request.respond(
                            tiny_http::Response::from_data(serde_json::to_vec(&session).unwrap())
                                .with_header(header),
                        );
                    } else if url == "/api" {
                        api_c.fetch_add(1, Ordering::SeqCst);
                        let mut body = Vec::new();
                        let mut req = request;
                        let _ = req.as_reader().read_to_end(&mut body);
                        let parsed: Value = serde_json::from_slice(&body).unwrap_or_default();
                        let call = &parsed["methodCalls"][0];
                        let answer = json!({
                            "sessionState": "s1",
                            "methodResponses": [[call[0], call[1], call[2]]]
                        });
                        let header = tiny_http::Header::from_bytes(
                            &b"Content-Type"[..],
                            &b"application/json"[..],
                        )
                        .unwrap();
                        let _ = req.respond(
                            tiny_http::Response::from_data(serde_json::to_vec(&answer).unwrap())
                                .with_header(header),
                        );
                    } else {
                        let _ = request.respond(
                            tiny_http::Response::from_string("not found").with_status_code(404),
                        );
                    }
                }
            });

            Self {
                origin,
                stop,
                api_calls,
            }
        }
    }

    impl Drop for LocalHttpServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn spawn_ws_server<F>(handler: F) -> (String, Arc<AtomicBool>)
    where
        F: Fn(tungstenite::WebSocket<TcpStream>) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ws");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let handler = Arc::new(handler);
        thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let handler = Arc::clone(&handler);
                        thread::spawn(move || {
                            if let Some(ws) = accept_jmap(stream) {
                                handler(ws);
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("ws://127.0.0.1:{port}/ws"), stop)
    }

    #[test]
    fn stale_http_retry_after_does_not_leak_into_websocket_429() {
        let (ws_url, ws_stop) = spawn_ws_server(|mut ws| {
            while let Ok(msg) = ws.read() {
                let tungstenite::Message::Text(text) = msg else {
                    continue;
                };
                let frame: Value = serde_json::from_str(&text).unwrap();
                let answer = json!({
                    "@type": "RequestError",
                    "requestId": frame["id"],
                    "type": "urn:ietf:params:jmap:error:limit",
                    "status": 429,
                    "retryAfter": 2
                });
                let _ = ws.send(tungstenite::Message::text(answer.to_string()));
            }
        });

        let http = LocalHttpServer::start(ws_url, |req, _| {
            if req.url().starts_with("/download/") {
                let ra = tiny_http::Header::from_bytes(&b"Retry-After"[..], &b"25"[..]).unwrap();
                return Some(
                    tiny_http::Response::from_data(b"{}".to_vec())
                        .with_status_code(429)
                        .with_header(ra),
                );
            }
            None
        });

        let client = Client::builder()
            .use_websocket(true)
            .max_rate_limit_retries(1)
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        // Trigger an HTTP 429 with Retry-After: 25 on this thread.
        let dl_err = client
            .download_blob(&Id::new("a1"), &Id::new("b1"), "f.bin", 1024)
            .expect_err("download 429");
        assert!(
            matches!(
                dl_err,
                Error::RateLimited {
                    retry_after: Some(d),
                    ..
                } if d == Duration::from_secs(25)
            ),
            "{dl_err:?}"
        );

        // Next call runs over WebSocket and gets a WS RequestError with retryAfter: 2.
        // It must report 2 s, never the stale 25 s from the earlier HTTP download.
        let ws_err = client
            .echo(json!({"probe": 1}))
            .expect_err("ws 429 must fail with max_rate_limit_retries=1");
        match ws_err {
            Error::RateLimited { retry_after, .. } => {
                assert_eq!(
                    retry_after,
                    Some(Duration::from_secs(2)),
                    "stale HTTP Retry-After leaked into WebSocket 429"
                );
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }

        ws_stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn stale_http_retry_after_does_not_leak_into_websocket_method_limit() {
        let (ws_url, ws_stop) = spawn_ws_server(|mut ws| {
            while let Ok(msg) = ws.read() {
                let tungstenite::Message::Text(text) = msg else {
                    continue;
                };
                let frame: Value = serde_json::from_str(&text).unwrap();
                let call_id = frame["methodCalls"][0][2].as_str().unwrap_or("c0");
                let answer = json!({
                    "@type": "Response",
                    "requestId": frame["id"],
                    "sessionState": "s1",
                    "methodResponses": [["error", { "type": "limit", "retryAfter": 3 }, call_id]]
                });
                let _ = ws.send(tungstenite::Message::text(answer.to_string()));
            }
        });

        let http = LocalHttpServer::start(ws_url, |req, _| {
            if req.url().starts_with("/download/") {
                let ra = tiny_http::Header::from_bytes(&b"Retry-After"[..], &b"25"[..]).unwrap();
                return Some(
                    tiny_http::Response::from_data(b"{}".to_vec())
                        .with_status_code(429)
                        .with_header(ra),
                );
            }
            None
        });

        let client = Client::builder()
            .use_websocket(true)
            .max_rate_limit_retries(1)
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        let _ = client.download_blob(&Id::new("a1"), &Id::new("b1"), "f.bin", 1024);

        let ws_err = client
            .single_call(&[CORE, MAIL], "Email/set", &json!({ "accountId": "a1" }))
            .expect_err("ws method limit");
        match ws_err {
            Error::RateLimited { retry_after, .. } => {
                assert_eq!(
                    retry_after,
                    Some(Duration::from_secs(3)),
                    "stale HTTP Retry-After leaked into WebSocket method limit"
                );
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }

        ws_stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn flapping_websocket_under_unified_push_backs_off_instead_of_resetting() {
        let accepts = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let accepts_c = Arc::clone(&accepts);
        let notify = Arc::new(Condvar::new());
        let notify_c = Arc::clone(&notify);

        let (ws_url, ws_stop) = spawn_ws_server(move |mut ws| {
            let mut guard = accepts_c.lock().unwrap();
            guard.push(Instant::now());
            notify_c.notify_all();
            drop(guard);
            // Close immediately after upgrade to simulate a flapping server or proxy.
            let _ = ws.close(None);
        });

        let http = LocalHttpServer::start(ws_url, |_, _| None);
        let initial = Duration::from_millis(40);
        let max_backoff = Duration::from_millis(320);
        let cfg = WebSocketTransportConfig {
            initial_backoff: initial,
            max_backoff,
            ..WebSocketTransportConfig::default()
        };

        let client = Client::builder()
            .use_websocket(true)
            .websocket_config(cfg)
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        let mut sub = client.unified_push(&["Email"]).expect("unified_push");
        let deadline = Instant::now() + Duration::from_secs(4);
        let times = {
            let mut guard = accepts.lock().unwrap();
            while guard.len() < 5 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "timed out waiting for 5 WS accepts");
                let (next, _) = notify.wait_timeout(guard, remaining).unwrap();
                guard = next;
            }
            guard.clone()
        };
        sub.stop();
        ws_stop.store(true, Ordering::Relaxed);

        let gaps: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
        // Expected exponential growth with [0.5, 1.0] jitter:
        // base 40ms, 80ms, 160ms, 320ms (fourth gap in [160ms, 320ms]).
        // Without the fix, every gap stays near [20ms, 40ms].
        assert!(
            gaps[3] >= Duration::from_millis(140),
            "flapping WebSocket did not back off; gaps were {gaps:?}"
        );
    }

    #[test]
    fn stable_websocket_resets_backoff_after_staying_connected() {
        let conn_index = Arc::new(AtomicUsize::new(0));
        let accepts = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let notify = Arc::new(Condvar::new());
        let drop_gate = Arc::new((Mutex::new(false), Condvar::new()));

        let conn_index_c = Arc::clone(&conn_index);
        let accepts_c = Arc::clone(&accepts);
        let notify_c = Arc::clone(&notify);
        let drop_gate_c = Arc::clone(&drop_gate);

        let (ws_url, ws_stop) = spawn_ws_server(move |mut ws| {
            let idx = conn_index_c.fetch_add(1, Ordering::SeqCst);
            {
                let mut guard = accepts_c.lock().unwrap();
                guard.push(Instant::now());
                notify_c.notify_all();
            }
            if idx < 2 {
                // First two connections drop immediately to grow backoff.
                let _ = ws.close(None);
                return;
            }
            if idx == 2 {
                // Third connection stays alive until the test releases drop_gate.
                let (lock, cv) = &*drop_gate_c;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cv.wait(ready).unwrap();
                }
                let _ = ws.close(None);
                return;
            }
            // Fourth connection stays open until dropped by client stop.
            while ws.read().is_ok() {}
        });

        let http = LocalHttpServer::start(ws_url, |_, _| None);
        let initial = Duration::from_millis(40);
        let max_backoff = Duration::from_millis(160);
        let cfg = WebSocketTransportConfig {
            initial_backoff: initial,
            max_backoff,
            ..WebSocketTransportConfig::default()
        };

        let client = Client::builder()
            .use_websocket(true)
            .websocket_config(cfg)
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        let mut sub = client.unified_push(&["Email"]).expect("unified_push");
        let deadline = Instant::now() + Duration::from_secs(4);
        {
            let mut guard = accepts.lock().unwrap();
            while guard.len() < 3 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "timed out waiting for 3rd WS accept");
                let (next, _) = notify.wait_timeout(guard, remaining).unwrap();
                guard = next;
            }
        }

        // Keep connection 3 alive longer than max_backoff, then drop it.
        thread::sleep(max_backoff + Duration::from_millis(60));
        let dropped_at = Instant::now();
        {
            let (lock, cv) = &*drop_gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        let fourth_at = {
            let mut guard = accepts.lock().unwrap();
            while guard.len() < 4 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "timed out waiting for 4th WS accept");
                let (next, _) = notify.wait_timeout(guard, remaining).unwrap();
                guard = next;
            }
            guard[3]
        };
        sub.stop();
        ws_stop.store(true, Ordering::Relaxed);

        let reconnect_gap = fourth_at.saturating_duration_since(dropped_at);
        assert!(
            reconnect_gap < Duration::from_millis(140),
            "a connection that lived past max_backoff should reset backoff to initial ({initial:?}), took {reconnect_gap:?}"
        );
    }

    #[test]
    fn http_to_websocket_reconnect_switch_does_not_consume_rate_limit_retry_budget() {
        let allow_ws = Arc::new(AtomicBool::new(true));
        let ws_429_remaining = Arc::new(AtomicUsize::new(0));
        let ws_calls = Arc::new(AtomicUsize::new(0));
        let active_socket: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));

        let allow_ws_c = Arc::clone(&allow_ws);
        let ws_429_c = Arc::clone(&ws_429_remaining);
        let ws_calls_c = Arc::clone(&ws_calls);
        let active_c = Arc::clone(&active_socket);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ws");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let ws_stop = Arc::new(AtomicBool::new(false));
        let ws_stop_c = Arc::clone(&ws_stop);
        thread::spawn(move || {
            while !ws_stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if !allow_ws_c.load(Ordering::SeqCst) {
                            drop(stream);
                            continue;
                        }
                        let _ = stream.set_nonblocking(false);
                        let clone = stream.try_clone().ok();
                        let ws_429_c = Arc::clone(&ws_429_c);
                        let ws_calls_c = Arc::clone(&ws_calls_c);
                        let active_c = Arc::clone(&active_c);
                        thread::spawn(move || {
                            let Some(mut ws) = accept_jmap(stream) else {
                                return;
                            };
                            *active_c.lock().unwrap() = clone;
                            while let Ok(msg) = ws.read() {
                                let tungstenite::Message::Text(text) = msg else {
                                    continue;
                                };
                                let frame: Value = serde_json::from_str(&text).unwrap();
                                if frame["@type"] != "Request" {
                                    continue;
                                }
                                ws_calls_c.fetch_add(1, Ordering::SeqCst);
                                let rem = ws_429_c.load(Ordering::SeqCst);
                                if rem > 0
                                    && ws_429_c
                                        .compare_exchange(
                                            rem,
                                            rem - 1,
                                            Ordering::SeqCst,
                                            Ordering::SeqCst,
                                        )
                                        .is_ok()
                                {
                                    let err = json!({
                                        "@type": "RequestError",
                                        "requestId": frame["id"],
                                        "type": "urn:ietf:params:jmap:error:limit",
                                        "status": 429,
                                        "retryAfter": 0
                                    });
                                    let _ = ws.send(tungstenite::Message::text(err.to_string()));
                                    continue;
                                }
                                let call = &frame["methodCalls"][0];
                                let resp = json!({
                                    "@type": "Response",
                                    "requestId": frame["id"],
                                    "sessionState": "s1",
                                    "methodResponses": [[call[0], call[1], call[2]]]
                                });
                                let _ = ws.send(tungstenite::Message::text(resp.to_string()));
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        let ws_url = format!("ws://127.0.0.1:{port}/ws");

        let http_arrived = Arc::new((Mutex::new(false), Condvar::new()));
        let http_release = Arc::new((Mutex::new(false), Condvar::new()));
        let http_arrived_c = Arc::clone(&http_arrived);
        let http_release_c = Arc::clone(&http_release);

        let http = LocalHttpServer::start(ws_url, move |req, _| {
            if req.url() == "/api" {
                let (lock, cv) = &*http_arrived_c;
                *lock.lock().unwrap() = true;
                cv.notify_all();

                let (rlock, rcv) = &*http_release_c;
                let mut rel = rlock.lock().unwrap();
                while !*rel {
                    rel = rcv.wait(rel).unwrap();
                }
                let header =
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap();
                return Some(
                    tiny_http::Response::from_data(
                        serde_json::to_vec(&json!({
                            "sessionState": "s1",
                            "methodResponses": [["Core/echo", {"from": "http"}, "c1"]]
                        }))
                        .unwrap(),
                    )
                    .with_header(header),
                );
            }
            None
        });

        let cfg = WebSocketTransportConfig {
            initial_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(80),
            ..WebSocketTransportConfig::default()
        };
        let client = Client::builder()
            .use_websocket(true)
            .websocket_config(cfg)
            .timeout(Duration::from_secs(5))
            .max_rate_limit_retries(2)
            .max_retry_after(Duration::from_millis(20))
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        let mut sub = client.unified_push(&["Email"]).expect("push");
        // Warm WebSocket so ever_connected = true.
        assert_eq!(client.echo(json!({"warm": 1})).unwrap(), json!({"warm": 1}));

        // Take WebSocket down while keeping upgrades blocked.
        allow_ws.store(false, Ordering::SeqCst);
        if let Some(sock) = active_socket.lock().unwrap().take() {
            let _ = sock.shutdown(std::net::Shutdown::Both);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while client.transport_mode() != TransportMode::HttpFallback {
            assert!(Instant::now() < deadline, "did not enter HttpFallback");
            thread::sleep(Duration::from_millis(10));
        }

        // Next WS call will receive one 429, then succeed on retry.
        ws_calls.store(0, Ordering::SeqCst);
        ws_429_remaining.store(1, Ordering::SeqCst);

        let result = thread::scope(|scope| {
            scope.spawn(|| {
                let (lock, cv) = &*http_arrived;
                let mut arrived = lock.lock().unwrap();
                while !*arrived {
                    arrived = cv.wait(arrived).unwrap();
                }
                // Let the WebSocket reconnect while HTTP is parked.
                allow_ws.store(true, Ordering::SeqCst);
            });
            client.echo(json!({"moved": true}))
        });

        // Release parked HTTP thread so LocalHttpServer drops cleanly.
        {
            let (rlock, rcv) = &*http_release;
            *rlock.lock().unwrap() = true;
            rcv.notify_all();
        }
        sub.stop();
        ws_stop.store(true, Ordering::Relaxed);

        let val = result.expect(
            "switching from HTTP to reconnected WebSocket must not consume a rate-limit retry",
        );
        assert_eq!(val, json!({"moved": true}));
        assert_eq!(
            ws_calls.load(Ordering::SeqCst),
            2,
            "expected 1 rate-limited WS attempt plus 1 retry"
        );
    }

    #[test]
    fn websocket_429_retries_idempotent_and_never_retries_non_idempotent() {
        let ws_calls = Arc::new(AtomicUsize::new(0));
        let ws_429s = Arc::new(AtomicUsize::new(2));
        let ws_calls_c = Arc::clone(&ws_calls);
        let ws_429s_c = Arc::clone(&ws_429s);

        let (ws_url, ws_stop) = spawn_ws_server(move |mut ws| {
            while let Ok(msg) = ws.read() {
                let tungstenite::Message::Text(text) = msg else {
                    continue;
                };
                let frame: Value = serde_json::from_str(&text).unwrap();
                ws_calls_c.fetch_add(1, Ordering::SeqCst);
                let rem = ws_429s_c.load(Ordering::SeqCst);
                if rem > 0
                    && ws_429s_c
                        .compare_exchange(rem, rem - 1, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                {
                    let err = json!({
                        "@type": "RequestError",
                        "requestId": frame["id"],
                        "type": "urn:ietf:params:jmap:error:limit",
                        "status": 429,
                        "retryAfter": 0
                    });
                    let _ = ws.send(tungstenite::Message::text(err.to_string()));
                    continue;
                }
                let call = &frame["methodCalls"][0];
                let resp = json!({
                    "@type": "Response",
                    "requestId": frame["id"],
                    "sessionState": "s1",
                    "methodResponses": [[call[0], call[1], call[2]]]
                });
                let _ = ws.send(tungstenite::Message::text(resp.to_string()));
            }
        });

        let http = LocalHttpServer::start(ws_url, |_, _| None);
        let client = Client::builder()
            .use_websocket(true)
            .max_rate_limit_retries(3)
            .max_retry_after(Duration::from_millis(50))
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        // Idempotent Core/echo retries twice on WS 429 and succeeds on attempt 3.
        let echoed = client
            .echo(json!({"ok": 1}))
            .expect("idempotent WS 429 must retry and succeed");
        assert_eq!(echoed, json!({"ok": 1}));
        assert_eq!(ws_calls.load(Ordering::SeqCst), 3);
        assert_eq!(http.api_calls.load(Ordering::SeqCst), 0);

        // Non-idempotent Email/set never retries on WS 429.
        ws_calls.store(0, Ordering::SeqCst);
        ws_429s.store(3, Ordering::SeqCst);
        let err = client
            .single_call(&[CORE, MAIL], "Email/set", &json!({ "accountId": "a1" }))
            .expect_err("non-idempotent WS 429 must fail");
        assert!(
            matches!(
                err,
                Error::RateLimited {
                    method: Some(ref m),
                    ..
                } if m == "Email/set"
            ),
            "{err:?}"
        );
        assert_eq!(
            ws_calls.load(Ordering::SeqCst),
            1,
            "non-idempotent call must never retry on WS 429"
        );
        assert_eq!(http.api_calls.load(Ordering::SeqCst), 0);

        ws_stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn websocket_429_backoff_respects_cancel_flag() {
        let cancel = CancelFlag::new();
        let cancel_c = cancel.clone();
        let ws_calls = Arc::new(AtomicUsize::new(0));
        let ws_calls_c = Arc::clone(&ws_calls);

        let (ws_url, ws_stop) = spawn_ws_server(move |mut ws| {
            while let Ok(msg) = ws.read() {
                let tungstenite::Message::Text(text) = msg else {
                    continue;
                };
                let frame: Value = serde_json::from_str(&text).unwrap();
                ws_calls_c.fetch_add(1, Ordering::SeqCst);
                let err = json!({
                    "@type": "RequestError",
                    "requestId": frame["id"],
                    "type": "urn:ietf:params:jmap:error:limit",
                    "status": 429,
                    "retryAfter": 30
                });
                let _ = ws.send(tungstenite::Message::text(err.to_string()));
                let flag = cancel_c.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(40));
                    flag.cancel();
                });
            }
        });

        let http = LocalHttpServer::start(ws_url, |_, _| None);
        let client = Client::builder()
            .use_websocket(true)
            .cancel_flag(cancel)
            .max_rate_limit_retries(3)
            .max_retry_after(Duration::from_secs(30))
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        let start = Instant::now();
        let err = client
            .echo(json!({"cancel": true}))
            .expect_err("cancelled WS 429 backoff must fail");
        assert!(matches!(err, Error::Cancelled), "{err:?}");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "cancellation during WS 429 backoff took {:?}",
            start.elapsed()
        );
        assert_eq!(ws_calls.load(Ordering::SeqCst), 1);

        ws_stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn websocket_timeout_falls_back_to_http_for_reads_and_not_for_writes() {
        let ws_calls = Arc::new(AtomicUsize::new(0));
        let ws_calls_c = Arc::clone(&ws_calls);

        // WebSocket server receives requests but never answers them, forcing TimedOut.
        let (ws_url, ws_stop) = spawn_ws_server(move |mut ws| {
            while let Ok(msg) = ws.read() {
                if matches!(msg, tungstenite::Message::Text(_)) {
                    ws_calls_c.fetch_add(1, Ordering::SeqCst);
                }
            }
        });

        let http = LocalHttpServer::start(ws_url, |_, _| None);
        let cfg = WebSocketTransportConfig {
            timeouts: WebSocketTimeouts {
                connect: Duration::from_secs(5),
                request: Duration::from_millis(120),
            },
            ..WebSocketTransportConfig::default()
        };
        let client = Client::builder()
            .use_websocket(true)
            .websocket_config(cfg)
            .connect(&http.origin, Credentials::none())
            .expect("connect");

        // Idempotent Core/echo times out on WS and falls back to HTTP once.
        let read_res = client
            .echo(json!({"via": "fallback"}))
            .expect("idempotent timeout must fall back to HTTP");
        assert_eq!(read_res, json!({"via": "fallback"}));
        assert_eq!(ws_calls.load(Ordering::SeqCst), 1);
        assert_eq!(http.api_calls.load(Ordering::SeqCst), 1);

        // Non-idempotent Email/set times out on WS and MUST NOT fall back to HTTP.
        let write_req = Request::new([CORE, MAIL])
            .call("Email/set", &json!({ "accountId": "a1" }), "c99")
            .unwrap();
        let write_err = client
            .api_call(&write_req)
            .expect_err("non-idempotent WS timeout must not fall back to HTTP");
        assert!(matches!(write_err, Error::Transport(_)), "{write_err:?}");
        assert_eq!(ws_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            http.api_calls.load(Ordering::SeqCst),
            1,
            "non-idempotent WS timeout must never send a second request over HTTP"
        );

        ws_stop.store(true, Ordering::Relaxed);
    }
}
