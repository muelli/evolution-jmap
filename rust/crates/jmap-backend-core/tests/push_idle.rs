// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An idle push on the shared WebSocket sleeps, and a stop does not wait for a poll.
//! Its own test binary with one test: it counts the wakeups of the whole process.

#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use jmap_backend_core::push::PushRefresh;
use jmap_client::websocket::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use jmap_client::websocket::tungstenite::{Message, accept_hdr};
use jmap_client::{Client, Credentials};
use jmap_proto::Id;
use serde_json::json;

/// Serves the session. It sleeps in `accept`, so it adds no wakeups.
fn session_origin(ws_url: &str) -> String {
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
            "urn:ietf:params:jmap:websocket": {"url": ws_url, "supportsPush": true}
        }
    })
    .to_string();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept");
            let head = BufReader::new(stream.try_clone().unwrap()).lines();
            head.map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .for_each(drop);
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

/// Sends one `StateChange` on the newest connection for each state that arrives on the channel.
fn push_server() -> (String, Sender<String>, Receiver<()>) {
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
                let change = json!({"@type": "StateChange", "changed": {"a": {"Email": state}}});
                ws.send(Message::text(change.to_string())).expect("push");
            }
        }
    });
    (url, states, is_enabled)
}

/// The voluntary context switches of all threads of this process.
fn wakeups() -> u64 {
    std::fs::read_dir("/proc/self/task")
        .expect("tasks")
        .filter_map(|task| std::fs::read_to_string(task.ok()?.path().join("status")).ok())
        .filter_map(|status| {
            let line = status
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))?;
            line.trim().parse::<u64>().ok()
        })
        .sum()
}

#[test]
fn an_idle_push_sleeps_and_a_stop_ends_at_once() {
    let limit = Duration::from_secs(5);
    let (url, states, enabled) = push_server();
    let origin = session_origin(&url);
    let mut stops = Vec::new();
    for round in 0..3 {
        let client = Client::builder()
            .connect(&origin, Credentials::none())
            .expect("connect");
        let (refresh, refreshed) = channel();
        let mut push = PushRefresh::start_for_client(&client, &Id::new("a"), &["Email"], {
            move |_| {
                let _ = refresh.send(());
            }
        })
        .expect("push starts");
        enabled.recv_timeout(limit).expect("push is enabled");
        refreshed.recv_timeout(limit).expect("the first connect");

        if round == 0 {
            thread::sleep(Duration::from_millis(300));
            let before = wakeups();
            thread::sleep(Duration::from_secs(2));
            let woke = wakeups() - before;
            assert!(woke <= 10, "{woke} wakeups in 2 s with nothing to do");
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
        "each stop waited for a poll: {stops:?}"
    );
}
