// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The EventSource response head must arrive within the head read timeout in total.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::eventsource::{EventSourceSubscription, EventSourceTimeouts, SharedHeaders};
use jmap_blocking::transport::CancelFlag;

#[test]
fn a_response_head_that_drips_header_lines_ends_at_the_head_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let stop = common::stop_flag();
    let stop_srv = std::sync::Arc::clone(&stop);

    // Send a status line, then one header line each 100 ms and never the blank line.
    // Return the time from the first connection to the second one.
    let server = common::BoundedThread::spawn("es-drip-server", move || {
        let mut stream = common::accept_bounded(&listener, &stop_srv, Duration::from_secs(10))?;
        let first = Instant::now();
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\n").ok()?;
        let mut n = 0u32;
        while first.elapsed() < Duration::from_secs(10) && !stop_srv.load(Ordering::Acquire) {
            if listener.accept().is_ok() {
                return Some(first.elapsed());
            }
            if stream
                .write_all(format!("X-Pad-{n}: x\r\n").as_bytes())
                .is_err()
            {
                // The client gave up on this head; wait for its next try.
                return common::accept_bounded(&listener, &stop_srv, Duration::from_secs(5))
                    .map(|_| first.elapsed());
            }
            n += 1;
            thread::sleep(Duration::from_millis(100));
        }
        None
    });

    let timeouts = EventSourceTimeouts {
        connect: Duration::from_secs(2),
        read_head: Duration::from_millis(500),
        stream_read: Duration::from_secs(300),
    };
    let mut subscription = EventSourceSubscription::start_with_timeouts(
        format!("http://{addr}/eventsource"),
        SharedHeaders::new(Vec::new()),
        CancelFlag::new(),
        timeouts,
    );
    let second = server.join_timeout(Duration::from_secs(20));
    stop.store(true, Ordering::Release);
    subscription.stop();

    let second =
        second.expect("the client never gave up on the head and never reconnected in 10 s");
    // 500 ms head timeout plus the first backoff of 500 ms.
    assert!(
        second < Duration::from_secs(4),
        "the head timeout is 500 ms, the second connection came after {second:?}"
    );
}
