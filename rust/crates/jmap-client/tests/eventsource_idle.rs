// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An idle EventSource connection and its fallback supervisor sleep until
//! data arrives or the subscription stops, and a close ends the pump at once.
//! Its own test binary with one test: it counts the wakeups of the whole process.

#![cfg(all(target_os = "linux", feature = "transport-ureq", feature = "websocket"))]

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::eventsource::{EventSourceSubscription, SharedHeaders};
use jmap_blocking::transport::CancelFlag;
use jmap_blocking::{
    Client, Credentials, UnifiedPushItem, WebSocketLimits, WebSocketTimeouts,
    WebSocketTransportConfig,
};
use serde_json::json;

/// Serves a JMAP session and a quiet chunked EventSource stream.
/// Every server thread blocks on `accept` or a channel, adding no wakeups.
fn quiet_eventsource_origin(ws_url: &str, supports_push: bool) -> (String, Sender<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let session = json!({
        "username": "t@example.com",
        "apiUrl": format!("{origin}/api"),
        "downloadUrl": format!("{origin}/d/{{accountId}}/{{blobId}}/{{name}}"),
        "uploadUrl": format!("{origin}/u/{{accountId}}"),
        "eventSourceUrl": format!("{origin}/es/"),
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
            "urn:ietf:params:jmap:websocket": {"url": ws_url, "supportsPush": supports_push}
        }
    })
    .to_string();

    let (states_tx, states_rx) = channel::<String>();
    let states_rx = std::sync::Arc::new(std::sync::Mutex::new(states_rx));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept");
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request_line = lines.next().and_then(Result::ok).unwrap_or_default();
            for line in lines.map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
            }
            if request_line.starts_with("GET /es/") {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Transfer-Encoding: chunked\r\n\r\n"
                );
                let _ = stream.flush();
                let rx = std::sync::Arc::clone(&states_rx);
                thread::spawn(move || {
                    loop {
                        let next = rx.lock().unwrap().recv();
                        match next {
                            Ok(state) if !state.is_empty() => {
                                let change = json!({
                                    "@type": "StateChange",
                                    "changed": {"a": {"Email": state}}
                                });
                                let frame = format!("event: state\ndata: {change}\n\n");
                                let chunk = format!("{:x}\r\n{frame}\r\n", frame.len());
                                if stream.write_all(chunk.as_bytes()).is_err()
                                    || stream.flush().is_err()
                                {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                });
            } else {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{session}",
                    session.len()
                );
            }
        }
    });
    (origin, states_tx)
}

/// Refuses each EventSource request with HTTP 500 and reports every attempt.
/// Blocks in `accept`, so it adds no idle wakeups.
fn failing_eventsource_server() -> (String, Receiver<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/es/", listener.local_addr().unwrap());
    let (attempt_tx, attempt_rx) = channel();
    thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let mut stream = stream.expect("accept");
            let lines = BufReader::new(stream.try_clone().unwrap()).lines();
            for line in lines.map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
            }
            let _ = write!(
                stream,
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.flush();
            let _ = attempt_tx.send(index + 1);
        }
    });
    (url, attempt_rx)
}

/// The threads of this process.
fn threads() -> HashSet<OsString> {
    std::fs::read_dir("/proc/self/task")
        .expect("tasks")
        .filter_map(|task| Some(task.ok()?.file_name()))
        .collect()
}

/// The voluntary context switches of all threads of this process that are not in `earlier`.
///
/// ThreadSanitizer has a thread of its own, which wakes 10 times in a second.
fn wakeups(earlier: &HashSet<OsString>) -> u64 {
    threads()
        .difference(earlier)
        .filter_map(|task| {
            let path = Path::new("/proc/self/task").join(task).join("status");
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

fn wait_for_fallback_connected(sub: &jmap_blocking::UnifiedPushSubscription, limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Some(UnifiedPushItem::FallbackConnected) = sub.recv_item_timeout(remaining) {
            return;
        }
    }
    panic!("fallback EventSource never reported FallbackConnected");
}

#[test]
fn an_idle_eventsource_sleeps_and_a_close_ends_at_once() {
    let earlier = threads();
    let limit = Duration::from_secs(5);

    // 1. Idle connected fallback EventSource on UnifiedPushSubscription:
    //    must sleep while idle, deliver events at once, and stop at once.
    let (origin, states) = quiet_eventsource_origin("ws://127.0.0.1:1/ws", false);
    let mut stops = Vec::new();
    for round in 0..3 {
        let client = Client::builder()
            .websocket_config(WebSocketTransportConfig {
                timeouts: WebSocketTimeouts::default(),
                limits: WebSocketLimits::default(),
                initial_backoff: Duration::from_secs(30),
                max_backoff: Duration::from_secs(30),
                event_source_ping_seconds: 0,
            })
            .connect(&origin, Credentials::none())
            .expect("connect");
        let mut push = client.unified_push(&["Email"]).expect("push starts");
        wait_for_fallback_connected(&push, limit);

        if round == 0 {
            thread::sleep(Duration::from_millis(300));
            let before = wakeups(&earlier);
            thread::sleep(Duration::from_secs(2));
            let woke = wakeups(&earlier) - before;
            assert!(
                woke <= 10,
                "idle fallback EventSource woke {woke} times in 2 s"
            );
        }

        let sent = Instant::now();
        states.send(format!("s{round}")).unwrap();
        let change = push
            .recv_timeout(limit)
            .expect("pushed StateChange arrives");
        assert!(
            sent.elapsed() < Duration::from_secs(1),
            "pushed change waited {:?}",
            sent.elapsed()
        );
        assert!(change.changed.contains_key(&jmap_proto::Id::new("a")));

        thread::sleep(Duration::from_millis(20));
        let stop = Instant::now();
        push.stop();
        stops.push(stop.elapsed());
        states.send(String::new()).unwrap();
    }
    let fastest = stops.iter().min().unwrap();
    assert!(
        *fastest < Duration::from_millis(100),
        "each fallback EventSource stop waited for a poll: {stops:?}"
    );

    // 2. Standalone EventSourceSubscription during reconnect backoff:
    //    after 4 failed attempts backoff is 4 s, so a 2 s window sleeps with
    //    no polling, and stop() ends the backoff immediately.
    let (bad_url, attempts) = failing_eventsource_server();
    let mut sub =
        EventSourceSubscription::start(bad_url, SharedHeaders::new(Vec::new()), CancelFlag::new());
    for expected in 1..=4 {
        let seen = attempts
            .recv_timeout(Duration::from_secs(6))
            .expect("expected failed attempt before 4 s backoff");
        assert_eq!(seen, expected);
    }
    thread::sleep(Duration::from_millis(150));
    let before = wakeups(&earlier);
    thread::sleep(Duration::from_secs(2));
    let woke = wakeups(&earlier) - before;
    assert!(
        woke <= 10,
        "EventSource backoff woke {woke} times in 2 s while server is gone"
    );

    let stop = Instant::now();
    sub.stop();
    let stop_elapsed = stop.elapsed();
    assert!(
        stop_elapsed < Duration::from_millis(100),
        "stopping during backoff waited {stop_elapsed:?}"
    );

    // 3. UnifiedPushSubscription in HttpFallback when both WebSocket and
    //    EventSource are down: supervisor waits for WS retry and fallback ES
    //    sleeps in backoff with no polling, and stop() ends both at once.
    let closed_ws = TcpListener::bind("127.0.0.1:0").expect("bind closed ws");
    let closed_ws_url = format!("ws://{}/ws", closed_ws.local_addr().unwrap());
    drop(closed_ws);
    let (bad_es_url, fallback_attempts) = failing_eventsource_server();
    let (fallback_origin, _) = quiet_eventsource_origin_with_es(&closed_ws_url, true, &bad_es_url);
    let client = Client::builder()
        .websocket_config(WebSocketTransportConfig {
            timeouts: WebSocketTimeouts::default(),
            limits: WebSocketLimits::default(),
            initial_backoff: Duration::from_secs(30),
            max_backoff: Duration::from_secs(30),
            event_source_ping_seconds: 0,
        })
        .connect(&fallback_origin, Credentials::none())
        .expect("connect");
    let mut fallback_push = client.unified_push(&["Email"]).expect("push starts");
    for expected in 1..=4 {
        let seen = fallback_attempts
            .recv_timeout(Duration::from_secs(6))
            .expect("expected failed fallback ES attempt before 4 s backoff");
        assert_eq!(seen, expected);
    }
    thread::sleep(Duration::from_millis(150));
    let before = wakeups(&earlier);
    thread::sleep(Duration::from_secs(2));
    let woke = wakeups(&earlier) - before;
    assert!(
        woke <= 10,
        "server-gone fallback EventSource woke {woke} times in 2 s"
    );

    let stop = Instant::now();
    fallback_push.stop();
    let stop_elapsed = stop.elapsed();
    assert!(
        stop_elapsed < Duration::from_millis(100),
        "stopping server-gone fallback push waited {stop_elapsed:?}"
    );
}

fn quiet_eventsource_origin_with_es(
    ws_url: &str,
    supports_push: bool,
    event_source_url: &str,
) -> (String, Sender<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let session = json!({
        "username": "t@example.com",
        "apiUrl": format!("{origin}/api"),
        "downloadUrl": format!("{origin}/d/{{accountId}}/{{blobId}}/{{name}}"),
        "uploadUrl": format!("{origin}/u/{{accountId}}"),
        "eventSourceUrl": event_source_url,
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
            "urn:ietf:params:jmap:websocket": {"url": ws_url, "supportsPush": supports_push}
        }
    })
    .to_string();
    let (tx, _rx) = channel::<String>();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept");
            let lines = BufReader::new(stream.try_clone().unwrap()).lines();
            for line in lines.map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{session}",
                session.len()
            );
        }
    });
    (origin, tx)
}
