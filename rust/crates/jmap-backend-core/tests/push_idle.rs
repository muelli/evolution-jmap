// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An idle push sleeps, and a stop does not wait for a poll.
//! Its own test binary with one test: it counts the wakeups of the whole process.

#![cfg(target_os = "linux")]

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use jmap_backend_core::push::PushRefresh;
use jmap_client::transport::UreqTransport;
use jmap_client::websocket::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use jmap_client::websocket::tungstenite::{Message, accept_hdr};
use jmap_client::{Client, Credentials};
use jmap_proto::Id;
use serde_json::json;

/// Serves a session with push on `push_url`, a WebSocket or an EventSource.
/// It sleeps in `accept`, so it adds no wakeups.
fn session_origin(push_url: &str) -> String {
    let is_websocket = push_url.starts_with("ws:");
    let event_source_url = if is_websocket { "" } else { push_url };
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
            "urn:ietf:params:jmap:websocket": {"url": push_url, "supportsPush": is_websocket}
        }
    })
    .to_string();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept");
            read_head(&stream);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{session}",
                session.len()
            );
        }
    });
    origin
}

fn read_head(stream: &TcpStream) {
    let head = BufReader::new(stream.try_clone().unwrap()).lines();
    head.map_while(Result::ok)
        .take_while(|line| !line.is_empty())
        .for_each(drop);
}

fn state_change(state: &str) -> String {
    json!({"@type": "StateChange", "changed": {"a": {"Email": state}}}).to_string()
}

/// Like [`websocket_server`], with an event stream (RFC 8620 Section 7.3).
fn event_source_server() -> (String, Sender<String>, Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/es/", listener.local_addr().unwrap());
    let (states, to_send) = channel::<String>();
    let (enabled, is_enabled) = channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept");
            read_head(&stream);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Transfer-Encoding: chunked\r\n\r\n"
            )
            .expect("response head");
            let _ = enabled.send(());
            while let Ok(state) = to_send.recv() {
                if state.is_empty() {
                    break;
                }
                let event = format!("event: state\ndata: {}\n\n", state_change(&state));
                write!(stream, "{:x}\r\n{event}\r\n", event.len()).expect("push");
            }
        }
    });
    (url, states, is_enabled)
}

/// Sends one `StateChange` on the newest connection for each state that arrives on the channel.
fn websocket_server() -> (String, Sender<String>, Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("ws://{}/ws", listener.local_addr().unwrap());
    let (states, to_send) = channel::<String>();
    let (enabled, is_enabled) = channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let stream: TcpStream = stream.expect("accept");
            #[allow(clippy::result_large_err)]
            let mut ws = accept_hdr(stream, |_: &Request, mut response: Response| {
                response
                    .headers_mut()
                    .insert("sec-websocket-protocol", "jmap".parse().unwrap());
                Ok::<_, ErrorResponse>(response)
            })
            .expect("server handshake");
            let _ = ws.read();
            let _ = enabled.send(());
            while let Ok(state) = to_send.recv() {
                if state.is_empty() {
                    break;
                }
                ws.send(Message::text(state_change(&state))).expect("push");
            }
        }
    });
    (url, states, is_enabled)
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

/// Which connection carries the push.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Push {
    SharedWebSocket,
    SecondWebSocket,
    EventSource,
}

#[test]
fn an_idle_push_sleeps_and_a_stop_ends_at_once() {
    for push in [
        Push::SharedWebSocket,
        Push::SecondWebSocket,
        Push::EventSource,
    ] {
        check(push);
    }
}

fn check(kind: Push) {
    let earlier = threads();
    let limit = Duration::from_secs(5);
    let (url, states, enabled) = match kind {
        Push::EventSource => event_source_server(),
        Push::SharedWebSocket | Push::SecondWebSocket => websocket_server(),
    };
    let origin = session_origin(&url);
    let mut stops = Vec::new();
    for round in 0..3 {
        // A client with its own HTTP transport has no WebSocket for its requests.
        let builder = match kind {
            Push::SecondWebSocket => Client::builder().transport(UreqTransport::default()),
            Push::SharedWebSocket | Push::EventSource => Client::builder(),
        };
        let client = builder
            .connect(&origin, Credentials::none())
            .expect("connect");
        let (refresh, refreshed) = channel();
        let mut push = PushRefresh::start_for_client(&client, &Id::new("a"), &["Email"], {
            move |_| {
                let _ = refresh.send(());
            }
        })
        .expect("push starts");
        assert_eq!(push.is_websocket(), kind != Push::EventSource);
        enabled.recv_timeout(limit).expect("push is enabled");
        refreshed.recv_timeout(limit).expect("the first connect");

        // The reader of a second WebSocket polls its socket, so only its stop is checked.
        if round == 0 && kind != Push::SecondWebSocket {
            thread::sleep(Duration::from_millis(300));
            let before = wakeups(&earlier);
            thread::sleep(Duration::from_secs(2));
            let woke = wakeups(&earlier) - before;
            assert!(
                woke <= 6,
                "{kind:?}: {woke} wakeups in 2 s with nothing to do"
            );
        }
        // A thread that sleeps for long must still see the change at once.
        let sent = Instant::now();
        states.send(format!("s{round}")).unwrap();
        refreshed.recv_timeout(limit).expect("the change arrives");
        assert!(sent.elapsed() < Duration::from_secs(1));

        thread::sleep(Duration::from_millis(20));
        let stop = Instant::now();
        push.stop();
        stops.push(stop.elapsed());
        states.send(String::new()).unwrap();
    }
    let fastest = stops.iter().min().unwrap();
    assert!(
        *fastest < Duration::from_millis(100),
        "{kind:?}: each stop waited for a poll: {stops:?}"
    );
}
