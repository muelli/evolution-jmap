// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify `GET /eventsource` behavior (RFC 8620 §7.1 and §7.3).
//! Use a raw stream. This crate has no SSE client dependency.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::Duration;

use jmap_mock::MockServer;
use jmap_proto::push::StateChange;
use jmap_proto::{Id, State};

/// Open `GET /eventsource?{query}` and return the connected stream.
fn open_eventsource(server: &MockServer, query: &str) -> TcpStream {
    let address = server
        .origin()
        .strip_prefix("http://")
        .expect("the mock serves plain HTTP")
        .to_owned();
    let mut stream = TcpStream::connect(&address).expect("connect to the mock");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let request = format!(
        "GET /eventsource?{query} HTTP/1.1\r\n\
         Host: {address}\r\n\
         Connection: close\r\n\
         \r\n"
    );
    stream.write_all(request.as_bytes()).expect("write request");
    stream
}

#[test]
fn a_pushed_state_change_arrives_as_an_sse_state_event() {
    let server = MockServer::builder().start();
    let mut stream = open_eventsource(&server, "types=*&closeafter=state&ping=0");

    // `closeafter=state` closes the stream after one state event arrives.
    let (done_tx, done_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read the response");
        let _ = done_tx.send(response);
    });

    server.wait_for_event_source_subscriber(Duration::from_secs(5));

    let mut types = BTreeMap::new();
    types.insert("Email".to_owned(), State::new("d35ecb040aab"));
    let mut changed = BTreeMap::new();
    changed.insert(Id::new("a3123"), types);
    server.push_state_change(&StateChange::new(changed));

    let response = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the reader thread finished within timeout");
    reader.join().expect("the reader thread finished");
    assert!(
        response.contains("Content-Type: text/event-stream"),
        "{response}"
    );
    assert!(response.contains("event: state"), "{response}");
    assert!(response.contains("\"@type\":\"StateChange\""), "{response}");
    assert!(response.contains("\"a3123\""), "{response}");
    assert!(response.contains("d35ecb040aab"), "{response}");
}

#[test]
fn a_subscriber_filtered_by_types_only_receives_matching_pushes() {
    let server = MockServer::builder().start();
    let stream = open_eventsource(&server, "types=ContactCard&closeafter=no&ping=0");
    let mut reader = BufReader::new(stream);

    server.wait_for_event_source_subscriber(Duration::from_secs(5));

    // A push with a non-matching type must emit no state event.
    server.push_state_change(&StateChange::new(BTreeMap::from([(
        Id::new("a1"),
        BTreeMap::from([("Mailbox".to_owned(), State::new("1"))]),
    )])));

    // A push with a matching type must still arrive as a state event.
    let mut changed = BTreeMap::new();
    changed.insert(
        Id::new("a1"),
        BTreeMap::from([
            ("Mailbox".to_owned(), State::new("2")),
            ("ContactCard".to_owned(), State::new("1")),
        ]),
    );
    server.push_state_change(&StateChange::new(changed));

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read a line");
        assert!(n > 0, "connection closed before the matching push arrived");
        if line.trim_end() == "event: state" {
            break;
        }
    }
    let mut data = String::new();
    reader.read_line(&mut data).expect("read the data line");
    assert!(data.contains("ContactCard"), "{data}");
    assert!(
        !data.contains("\"Mailbox\""),
        "the unmatched type leaked through: {data}"
    );
}

#[test]
fn a_second_subscriber_also_receives_the_push() {
    let server = MockServer::builder().start();
    let mut first = open_eventsource(&server, "types=*&closeafter=state&ping=0");
    let mut second = open_eventsource(&server, "types=*&closeafter=state&ping=0");

    let (first_tx, first_rx) = mpsc::channel();
    let first_reader = std::thread::spawn(move || {
        let mut response = String::new();
        first.read_to_string(&mut response).expect("read first");
        let _ = first_tx.send(response);
    });
    let (second_tx, second_rx) = mpsc::channel();
    let second_reader = std::thread::spawn(move || {
        let mut response = String::new();
        second.read_to_string(&mut response).expect("read second");
        let _ = second_tx.send(response);
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let count = {
            let state = server.state();
            let state = state.lock().unwrap();
            state.event_source.subscriber_count()
        };
        if count >= 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "only {count} of 2 subscribers connected in time"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    server.push_state_change(&StateChange::new(BTreeMap::from([(
        Id::new("a1"),
        BTreeMap::from([("Mailbox".to_owned(), State::new("1"))]),
    )])));

    let first_response = first_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first reader finished within timeout");
    let second_response = second_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second reader finished within timeout");
    first_reader.join().expect("first reader finished");
    second_reader.join().expect("second reader finished");
    assert!(first_response.contains("event: state"), "{first_response}");
    assert!(
        second_response.contains("event: state"),
        "{second_response}"
    );
}

#[test]
fn a_configured_ping_interval_pings_when_nothing_is_pushed() {
    let server = MockServer::builder().start();
    let stream = open_eventsource(&server, "types=*&closeafter=no&ping=1");
    let mut reader = BufReader::new(stream);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read a line");
        assert!(n > 0, "connection closed before a ping event arrived");
        if line.trim_end() == "event: ping" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no ping event within 5s"
        );
    }
}

#[test]
fn closeafter_no_keeps_the_connection_open_past_one_push() {
    let server = MockServer::builder().start();
    let stream = open_eventsource(&server, "types=*&closeafter=no&ping=0");
    let mut reader = BufReader::new(stream);

    server.wait_for_event_source_subscriber(Duration::from_secs(5));
    server.push_state_change(&StateChange::new(BTreeMap::from([(
        Id::new("a1"),
        BTreeMap::from([("Mailbox".to_owned(), State::new("1"))]),
    )])));

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read a line");
        assert!(n > 0, "connection closed after only one push");
        if line.trim_end() == "event: state" {
            break;
        }
    }

    server.push_state_change(&StateChange::new(BTreeMap::from([(
        Id::new("a1"),
        BTreeMap::from([("Mailbox".to_owned(), State::new("2"))]),
    )])));
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read a line");
        assert!(n > 0, "connection closed before the second push");
        if line.trim_end() == "event: state" {
            break;
        }
    }
}

#[test]
fn a_held_eventsource_gets_its_response_head_only_after_the_release() {
    let server = MockServer::builder().start();
    let hold = server.hold_event_source();
    let stream = open_eventsource(&server, "types=*&closeafter=no&ping=0");
    let mut reader = BufReader::new(stream);
    server.wait_for_event_source_subscriber(Duration::from_secs(5));

    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("set the read timeout");
    let mut status = String::new();
    assert!(
        reader.read_line(&mut status).is_err(),
        "the held request got a response: {status}"
    );

    hold.release();
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set the read timeout");
    reader.read_line(&mut status).expect("read the status line");
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
}
