// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify the `--websocket` and `--websocket-idle-limit` flags of `jmap-mockd`.

use std::net::TcpStream;
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::{Message, WebSocket};

mod common;

use common::Mockd;

const WEBSOCKET: &str = "urn:ietf:params:jmap:websocket";

fn session(mockd: &Mockd) -> Value {
    let (status, _, body) = mockd.request("GET", "/.well-known/jmap", b"");
    assert!(status.contains("200"), "{status}");
    serde_json::from_str(&body).expect("a session JSON body")
}

fn connect(mockd: &Mockd) -> WebSocket<TcpStream> {
    let url = session(mockd)["capabilities"][WEBSOCKET]["url"]
        .as_str()
        .expect("the session names a WebSocket URL")
        .to_owned();
    let address = mockd
        .origin
        .strip_prefix("http://")
        .expect("an http origin");
    let stream = TcpStream::connect(address).expect("connect to jmap-mockd");
    let request = tungstenite::ClientRequestBuilder::new(url.parse().expect("a WebSocket URI"))
        .with_sub_protocol("jmap");
    let (ws, _) = tungstenite::client(request, stream).expect("a WebSocket upgrade");
    ws.get_ref()
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("set a read timeout");
    ws
}

/// Return true if the server closed `ws` before `deadline`, false if it is still open.
fn closed_before(ws: &mut WebSocket<TcpStream>, deadline: Instant, ping: Option<Duration>) -> bool {
    let mut last_ping = Instant::now();
    while Instant::now() < deadline {
        if let Some(every) = ping
            && last_ping.elapsed() >= every
        {
            ws.send(Message::Ping(Vec::new().into()))
                .expect("send a ping");
            last_ping = Instant::now();
        }
        match ws.read() {
            Ok(Message::Close(_)) => return true,
            Ok(_) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return true,
        }
    }
    false
}

#[test]
fn the_websocket_flag_advertises_the_capability() {
    let mockd = Mockd::spawn(&["--websocket"]);
    assert!(
        session(&mockd)["capabilities"].get(WEBSOCKET).is_some(),
        "{}",
        session(&mockd)
    );
    let mut ws = connect(&mockd);
    assert!(
        !closed_before(&mut ws, Instant::now() + Duration::from_secs(2), None),
        "with no idle limit the server closed an idle WebSocket"
    );
}

#[test]
fn the_server_closes_a_websocket_that_sends_nothing_for_the_idle_limit() {
    let mockd = Mockd::spawn(&["--websocket-idle-limit", "1"]);
    let mut ws = connect(&mockd);
    let start = Instant::now();
    assert!(
        closed_before(&mut ws, start + Duration::from_secs(4), None),
        "the server kept an idle WebSocket open for 4 s"
    );
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900),
        "the server closed the WebSocket after {elapsed:?}, before the idle limit"
    );
}

#[test]
fn a_websocket_that_pings_stays_open_past_the_idle_limit() {
    let mockd = Mockd::spawn(&["--websocket-idle-limit", "1"]);
    let mut ws = connect(&mockd);
    assert!(
        !closed_before(
            &mut ws,
            Instant::now() + Duration::from_secs(3),
            Some(Duration::from_millis(300))
        ),
        "the server closed a WebSocket that sent a ping every 0.3 s"
    );
}
