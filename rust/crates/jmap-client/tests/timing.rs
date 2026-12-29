// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Timing, backoff jitter, wakeup, and cancellation tests for `jmap-client`.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::eventsource::{EventSourceSubscription, SharedHeaders};
use jmap_blocking::transport::{
    CancelFlag, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_blocking::{Client, Credentials};
use jmap_mock::MockServer;
use serde_json::json;

#[cfg(target_os = "linux")]
fn thread_voluntary_ctxt_switches() -> u64 {
    let status =
        std::fs::read_to_string("/proc/thread-self/status").expect("read /proc/thread-self/status");
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
            return rest
                .trim()
                .parse()
                .expect("numeric voluntary_ctxt_switches");
        }
    }
    panic!("voluntary_ctxt_switches missing from /proc/thread-self/status");
}

/// The threads of this process.
#[cfg(target_os = "linux")]
fn threads() -> std::collections::HashSet<std::ffi::OsString> {
    std::fs::read_dir("/proc/self/task")
        .expect("tasks")
        .filter_map(|task| Some(task.ok()?.file_name()))
        .collect()
}

/// The voluntary context switches of all threads of this process that are not in `earlier`.
///
/// ThreadSanitizer has a thread of its own, which wakes 10 times in a second.
#[cfg(target_os = "linux")]
fn wakeups(earlier: &std::collections::HashSet<std::ffi::OsString>) -> u64 {
    threads()
        .difference(earlier)
        .filter_map(|task| {
            let path = std::path::Path::new("/proc/self/task")
                .join(task)
                .join("status");
            std::fs::read_to_string(path).ok()
        })
        .filter_map(|status| {
            let line = status
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))?;
            line.trim().parse::<u64>().ok()
        })
        .sum()
}

/// Transport that returns one headerless HTTP 429 on the first JMAP API call,
/// then forwards to `UreqTransport`.
struct OneHeaderless429Transport {
    inner: UreqTransport,
    api_calls: AtomicUsize,
}

impl OneHeaderless429Transport {
    fn new() -> Self {
        Self {
            inner: UreqTransport::default(),
            api_calls: AtomicUsize::new(0),
        }
    }
}

impl Transport for OneHeaderless429Transport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let is_jmap = request.url.ends_with("/jmap") && !request.url.ends_with("/.well-known/jmap");
        if is_jmap && self.api_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(HttpResponse {
                status: 429,
                content_type: Some("application/problem+json".to_owned()),
                body: serde_json::to_vec(&json!({
                    "type": "urn:ietf:params:jmap:error:limit",
                    "status": 429,
                    "detail": "rate limited without Retry-After",
                }))
                .unwrap(),
                final_url: request.url.to_string(),
            });
        }
        self.inner.execute(request)
    }
}

/// Transport that returns one HTTP 429 with an explicit `Retry-After` seconds
/// duration, then forwards to `UreqTransport`.
struct OneRetryAfter429Transport {
    inner: UreqTransport,
    api_calls: AtomicUsize,
    retry_after: Duration,
}

impl Transport for OneRetryAfter429Transport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let is_jmap = request.url.ends_with("/jmap") && !request.url.ends_with("/.well-known/jmap");
        if is_jmap && self.api_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            jmap_blocking::transport::set_observed_retry_after(Some(self.retry_after));
            return Ok(HttpResponse {
                status: 429,
                content_type: Some("application/problem+json".to_owned()),
                body: serde_json::to_vec(&json!({
                    "type": "urn:ietf:params:jmap:error:limit",
                    "status": 429,
                    "detail": "rate limited with Retry-After",
                }))
                .unwrap(),
                final_url: request.url.to_string(),
            });
        }
        self.inner.execute(request)
    }
}

/// Serializes the whole-process wakeup measurement test against sibling tests
/// in this binary so parallel test threads do not skew `/proc/self/task` counts.
static PROCESS_WAKEUP_GATE: RwLock<()> = RwLock::new(());

#[test]
fn headerless_429_backoff_applies_jitter_below_full_base() {
    let _shared = PROCESS_WAKEUP_GATE.read().unwrap();
    let server = MockServer::builder().start();
    let origin = server.origin().to_owned();
    let clients: Vec<Client> = (0..8)
        .map(|_| {
            Client::builder()
                .max_rate_limit_retries(2)
                .transport(OneHeaderless429Transport::new())
                .connect(&origin, Credentials::none())
                .expect("connect")
        })
        .collect();
    let count = clients.len();

    let durations: Vec<Duration> = thread::scope(|scope| {
        let handles: Vec<_> = clients
            .into_iter()
            .map(|client| {
                scope.spawn(move || {
                    let start = Instant::now();
                    let _ = client.echo(json!({"k": 1})).expect("retry succeeds");
                    start.elapsed()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    // Base headerless 429 backoff on attempt 1 is 500 ms.
    // Without jitter, all 8 threads wait >= 500 ms. With [0.5, 1.0] jitter
    // (250..=500 ms), at least one thread finishes well under 470 ms.
    let under_470 = durations
        .iter()
        .filter(|&&d| d < Duration::from_millis(470))
        .count();
    assert!(
        under_470 >= 1,
        "headerless 429 backoff had no jitter; all {count} calls waited >= 470ms: {durations:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn rate_limit_backoff_sleep_does_not_poll_cpu() {
    let _shared = PROCESS_WAKEUP_GATE.read().unwrap();
    let server = MockServer::builder().start();
    let cancel = CancelFlag::new();
    let client = Client::builder()
        .cancel_flag(cancel.clone())
        .max_rate_limit_retries(2)
        .max_retry_after(Duration::from_secs(2))
        .transport(OneRetryAfter429Transport {
            inner: UreqTransport::default(),
            api_calls: AtomicUsize::new(0),
            retry_after: Duration::from_millis(500),
        })
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let before = thread_voluntary_ctxt_switches();
    let start = Instant::now();
    let _ = client.echo(json!({"sleep": true})).expect("retry succeeds");
    let elapsed = start.elapsed();
    let switches = thread_voluntary_ctxt_switches().saturating_sub(before);

    assert!(
        elapsed >= Duration::from_millis(450),
        "explicit Retry-After must still be honoured: elapsed {elapsed:?}"
    );
    // Old 20 ms polling loop caused ~25+ voluntary context switches on this thread
    // during a 500 ms backoff. A condvar wait uses <= 10 (including the two HTTP calls).
    assert!(
        switches <= 12,
        "429 backoff sleep woke the thread {switches} times in {elapsed:?}"
    );
}

#[test]
fn eventsource_reconnect_applies_jitter_below_full_base() {
    let _shared = PROCESS_WAKEUP_GATE.read().unwrap();
    let clients = 8usize;
    let first_gaps: Vec<Duration> = thread::scope(|scope| {
        let handles: Vec<_> = (0..clients)
            .map(|_| {
                scope.spawn(|| {
                    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
                    let addr = listener.local_addr().unwrap();
                    let stop = Arc::new(AtomicBool::new(false));
                    let stop_srv = Arc::clone(&stop);
                    let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
                    let times_srv = Arc::clone(&times);

                    let srv = thread::spawn(move || {
                        listener.set_nonblocking(true).unwrap();
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while !stop_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                            match listener.accept() {
                                Ok((mut stream, _)) => {
                                    times_srv.lock().unwrap().push(Instant::now());
                                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                                    let mut line = String::new();
                                    while reader.read_line(&mut line).unwrap_or(0) > 0
                                        && line != "\r\n"
                                    {
                                        line.clear();
                                    }
                                    let _ = stream.write_all(
                                        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
                                    );
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    thread::sleep(Duration::from_millis(2));
                                }
                                Err(_) => break,
                            }
                        }
                    });

                    let url = format!("http://{addr}/eventsource?types=*&closeafter=no&ping=0");
                    let cancel = CancelFlag::new();
                    let mut sub = EventSourceSubscription::start(
                        url,
                        SharedHeaders::new(Vec::new()),
                        cancel.clone(),
                    );
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while times.lock().unwrap().len() < 2 {
                        assert!(Instant::now() < deadline, "timed out waiting for reconnect");
                        thread::sleep(Duration::from_millis(5));
                    }
                    let gap = {
                        let t = times.lock().unwrap();
                        t[1] - t[0]
                    };
                    sub.stop();
                    stop.store(true, Ordering::Release);
                    srv.join().unwrap();
                    gap
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    // EventSource INITIAL_BACKOFF is 500 ms. Without jitter, all 8 reconnects wait >= 500 ms.
    let under_470 = first_gaps
        .iter()
        .filter(|&&d| d < Duration::from_millis(470))
        .count();
    assert!(
        under_470 >= 1,
        "EventSource reconnect had no jitter; all {clients} gaps were >= 470ms: {first_gaps:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn eventsource_backoff_sleep_does_not_poll_cpu_and_cancels_promptly() {
    let _exclusive = PROCESS_WAKEUP_GATE.write().unwrap();
    let earlier = threads();
    // Bind a port and immediately drop the listener so connect fails with ECONNREFUSED
    // and EventSource enters its reconnect backoff sleep.
    let addr = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().unwrap()
    };

    let url = format!("http://{addr}/eventsource?types=*&closeafter=no&ping=0");
    let cancel = CancelFlag::new();
    let mut sub =
        EventSourceSubscription::start(url, SharedHeaders::new(Vec::new()), cancel.clone());

    // Let the first connect fail and enter the first backoff (250..500 ms, then 500..1000 ms).
    thread::sleep(Duration::from_millis(40));
    let before = wakeups(&earlier);
    thread::sleep(Duration::from_millis(350));
    let switches = wakeups(&earlier).saturating_sub(before);

    let cancel_start = Instant::now();
    sub.stop();
    let cancel_elapsed = cancel_start.elapsed();

    assert!(
        cancel_elapsed < Duration::from_millis(100),
        "stopping EventSource during backoff took too long: {cancel_elapsed:?}"
    );
    // Old 50 ms polling loop woke the thread ~7+ times in 350 ms; condvar wait wakes <= 4 times
    // (including at most one retry transition).
    assert!(
        switches <= 5,
        "EventSource backoff sleep caused {switches} voluntary context switches in 350ms"
    );
}

#[cfg(feature = "websocket")]
mod ws_timing {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use jmap_blocking::websocket::tungstenite::{
        accept_hdr,
        handshake::server::{Request, Response},
    };
    use jmap_blocking::{
        Client, Credentials, WebSocketLimits, WebSocketTimeouts, WebSocketTransportConfig,
    };
    use serde_json::json;

    #[test]
    fn ws_transport_reconnect_applies_jitter_below_full_base() {
        let _shared = super::PROCESS_WAKEUP_GATE.read().unwrap();
        let clients = 8usize;
        let first_gaps: Vec<Duration> = thread::scope(|scope| {
            let handles: Vec<_> = (0..clients)
                .map(|_| {
                    scope.spawn(|| {
                        let ws_listener = TcpListener::bind("127.0.0.1:0").expect("bind ws");
                        let ws_addr = ws_listener.local_addr().unwrap();
                        let http_listener = TcpListener::bind("127.0.0.1:0").expect("bind http");
                        let http_addr = http_listener.local_addr().unwrap();

                        let stop = Arc::new(AtomicBool::new(false));
                        let stop_http = Arc::clone(&stop);
                        let stop_ws = Arc::clone(&stop);
                        let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
                        let times_ws = Arc::clone(&times);

                        let session_body = serde_json::to_vec(&json!({
                            "capabilities": {
                                "urn:ietf:params:jmap:core": {},
                                "urn:ietf:params:jmap:websocket": {
                                    "url": format!("ws://{ws_addr}/ws"),
                                    "supportsPush": true
                                }
                            },
                            "accounts": {},
                            "primaryAccounts": {},
                            "username": "u",
                            "apiUrl": format!("http://{http_addr}/jmap"),
                            "downloadUrl": format!("http://{http_addr}/dl/{{accountId}}/{{blobId}}/{{name}}"),
                            "uploadUrl": format!("http://{http_addr}/up/{{accountId}}"),
                            "eventSourceUrl": "",
                            "state": "s1"
                        }))
                        .unwrap();

                        let http_srv = thread::spawn(move || {
                            http_listener.set_nonblocking(true).unwrap();
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !stop_http.load(Ordering::Acquire) && Instant::now() < deadline {
                                match http_listener.accept() {
                                    Ok((mut stream, _)) => {
                                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                                        let mut buf = [0u8; 4096];
                                        let _ = stream.read(&mut buf);
                                        let resp = format!(
                                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                            session_body.len()
                                        );
                                        let _ = stream.write_all(resp.as_bytes());
                                        let _ = stream.write_all(&session_body);
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                        thread::sleep(Duration::from_millis(2));
                                    }
                                    Err(_) => break,
                                }
                            }
                        });

                        let ws_srv = thread::spawn(move || {
                            ws_listener.set_nonblocking(true).unwrap();
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !stop_ws.load(Ordering::Acquire) && Instant::now() < deadline {
                                match ws_listener.accept() {
                                    Ok((stream, _)) => {
                                        let _ = stream.set_nonblocking(false);
                                        #[allow(clippy::result_large_err)]
                                        let handshake = |_req: &Request, mut resp: Response| {
                                            resp.headers_mut().insert(
                                                "sec-websocket-protocol",
                                                "jmap".parse().unwrap(),
                                            );
                                            Ok(resp)
                                        };
                                        if let Ok(mut ws) = accept_hdr(stream, handshake) {
                                            times_ws.lock().unwrap().push(Instant::now());
                                            let _ = ws.close(None);
                                        }
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                        thread::sleep(Duration::from_millis(2));
                                    }
                                    Err(_) => break,
                                }
                            }
                        });

                        let cfg = WebSocketTransportConfig {
                            timeouts: WebSocketTimeouts {
                                connect: Duration::from_secs(2),
                                request: Duration::from_secs(2),
                            },
                            limits: WebSocketLimits::default(),
                            initial_backoff: Duration::from_millis(300),
                            max_backoff: Duration::from_millis(1200),
                            event_source_ping_seconds: 0,
                        };
                        let client = Client::builder()
                            .use_websocket(true)
                            .websocket_config(cfg)
                            .connect(&format!("http://{http_addr}"), Credentials::none())
                            .expect("connect");
                        let mut sub = client.unified_push(&["Email"]).expect("unified push");

                        let deadline = Instant::now() + Duration::from_secs(5);
                        while times.lock().unwrap().len() < 2 {
                            assert!(Instant::now() < deadline, "timed out waiting for WS reconnect");
                            thread::sleep(Duration::from_millis(5));
                        }
                        let gap = {
                            let t = times.lock().unwrap();
                            t[1] - t[0]
                        };
                        sub.stop();
                        stop.store(true, Ordering::Release);
                        ws_srv.join().unwrap();
                        http_srv.join().unwrap();
                        gap
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        // initial_backoff is 300 ms. Without jitter, all 8 reconnects wait >= 300 ms.
        // With [0.5, 1.0] jitter (150..=300 ms), at least one reconnects under 280 ms.
        let under_280 = first_gaps
            .iter()
            .filter(|&&d| d < Duration::from_millis(280))
            .count();
        assert!(
            under_280 >= 1,
            "WsTransportManager reconnect had no jitter; all {clients} gaps were >= 280ms: {first_gaps:?}"
        );
    }
}
