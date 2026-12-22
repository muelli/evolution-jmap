// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An idle HTTP connection that the path dropped must not carry a request.
//!
//! A server, a proxy or a NAT device can drop an idle connection and send no
//! close. A request on that connection gets no answer until the timeout.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use jmap_blocking::transport::{HttpMethod, HttpRequest, Transport, UreqTransport};

/// Read one request head. Return false when the client closed the connection.
fn read_request(stream: &mut TcpStream) -> bool {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return false,
        }
    }
    true
}

/// Answer the first request of each connection, then keep the connection
/// open and answer nothing more, as a path that dropped it silently.
fn spawn_server_that_forgets_connections() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().expect("local addr").port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            counter.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || {
                if !read_request(&mut stream) {
                    return;
                }
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok");
                // Read the later requests and answer none of them.
                while read_request(&mut stream) {}
            });
        }
    });
    (port, connections)
}

fn get(transport: &UreqTransport, url: &str) -> Result<Vec<u8>, String> {
    transport
        .execute(HttpRequest {
            method: HttpMethod::Get,
            url,
            headers: &[],
            body: None,
            cancel: None,
            max_response_bytes: 1024,
        })
        .map(|response| response.body)
        .map_err(|error| error.to_string())
}

#[test]
fn a_request_after_a_long_idle_time_uses_a_new_connection() {
    let (port, connections) = spawn_server_that_forgets_connections();
    let url = format!("http://127.0.0.1:{port}/jmap/download/a/b/c");
    let timeout = Duration::from_secs(2);
    let transport = UreqTransport::with_timeouts_and_idle_age(
        timeout,
        timeout,
        timeout,
        Duration::from_millis(200),
    );

    assert_eq!(get(&transport, &url).as_deref(), Ok(&b"ok"[..]));
    thread::sleep(Duration::from_millis(500));

    assert_eq!(
        get(&transport, &url).as_deref(),
        Ok(&b"ok"[..]),
        "the request went to the connection that was idle longer than the limit"
    );
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}

#[test]
fn a_request_after_a_short_idle_time_uses_the_same_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().expect("local addr").port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            counter.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || {
                while read_request(&mut stream) {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok");
                }
            });
        }
    });
    let url = format!("http://127.0.0.1:{port}/jmap/download/a/b/c");
    let transport = UreqTransport::new(Duration::from_secs(2));

    for _ in 0..3 {
        assert_eq!(get(&transport, &url).as_deref(), Ok(&b"ok"[..]));
    }

    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "the downloads of one sync must share a connection"
    );
}
