// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A server that floods the EventSource stream of a `PushRefresh` with
//! pushes, each with a new state string.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use jmap_backend_core::push::PushRefresh;
use jmap_proto::Id;

/// A flood server on a loopback port.
struct Flood {
    port: u16,
    /// The number of frames that the server wrote completely.
    written: Arc<AtomicUsize>,
    stop_writing: Arc<AtomicBool>,
    /// Set when the writer writes no more frames.
    finished: Arc<AtomicBool>,
}

impl Flood {
    /// Starts a server that answers one EventSource request, then writes
    /// frames until `stop_writing` is set. The connection stays open after.
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener.local_addr().expect("local address").port();
        let written = Arc::new(AtomicUsize::new(0));
        let stop_writing = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let flood = Self {
            port,
            written: Arc::clone(&written),
            stop_writing: Arc::clone(&stop_writing),
            finished: Arc::clone(&finished),
        };
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                // An error means that the client closed the connection.
                let _ = serve(stream, &written, &stop_writing, &finished);
            }
            finished.store(true, Ordering::SeqCst);
        });
        flood
    }

    fn url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/eventsource?types=ContactCard",
            self.port
        )
    }

    /// Stops the writes and returns the number of frames written.
    fn stop(&self) -> usize {
        self.stop_writing.store(true, Ordering::SeqCst);
        // A write of one frame can block for a long time on a busy client.
        // A count that stays the same is therefore not proof of the end.
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.finished.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the flood writer did not stop");
            thread::sleep(Duration::from_millis(10));
        }
        self.written.load(Ordering::SeqCst)
    }
}

fn serve(
    stream: TcpStream,
    written: &AtomicUsize,
    stop_writing: &AtomicBool,
    finished: &AtomicBool,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        line.clear();
    }
    let mut stream = stream;
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
    )?;
    let mut n = 0;
    while !stop_writing.load(Ordering::SeqCst) {
        let frame = frame(n);
        stream.write_all(format!("{:x}\r\n{frame}\r\n", frame.len()).as_bytes())?;
        n += 1;
        written.store(n, Ordering::SeqCst);
    }
    finished.store(true, Ordering::SeqCst);
    // Keep the connection open, so the client does not reconnect.
    thread::sleep(Duration::from_secs(60));
    Ok(())
}

/// One `event: state` frame of about 1 KiB with the new state string `n`.
fn frame(n: usize) -> String {
    format!(
        "event: state\ndata: {{\"@type\":\"StateChange\",\"changed\":{{\"a1\":{{\"ContactCard\":\"s{n}-{pad}\"}}}}}}\n\n",
        pad = "x".repeat(1000)
    )
}

fn counting_push(flood: &Flood, delay: Duration) -> (PushRefresh, Arc<AtomicUsize>) {
    let refreshes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&refreshes);
    let push = PushRefresh::start(
        flood.url(),
        Vec::new(),
        Id::new("a1"),
        vec!["ContactCard".to_owned()],
        move |_types: &[String]| {
            counter.fetch_add(1, Ordering::SeqCst);
            if !delay.is_zero() {
                thread::sleep(delay);
            }
        },
    );
    (push, refreshes)
}

/// A push flood loses no state change. Each new state string runs the
/// action once, also when the server writes as fast as the socket allows.
#[test]
fn a_push_flood_runs_the_action_once_for_each_new_state() {
    let flood = Flood::start();
    let (mut push, refreshes) = counting_push(&flood, Duration::ZERO);

    thread::sleep(Duration::from_secs(1));
    let written = flood.stop();
    assert!(written > 1000, "the flood wrote only {written} frames");

    // The first connect of the stream runs the action one more time.
    let expected = written + 1;
    let deadline = Instant::now() + Duration::from_secs(20);
    while refreshes.load(Ordering::SeqCst) < expected {
        assert!(
            Instant::now() < deadline,
            "{} of {written} pushes ran the action",
            refreshes.load(Ordering::SeqCst)
        );
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(100));
    assert_eq!(refreshes.load(Ordering::SeqCst), expected);
    push.stop();
}

/// A slow action lets pushes queue up in the client. A stop during the
/// flood does not work through that queue: it returns promptly, and no
/// action starts after it returns.
#[test]
fn stopping_during_a_push_flood_does_not_work_through_the_queue() {
    let flood = Flood::start();
    let (mut push, refreshes) = counting_push(&flood, Duration::from_millis(1));

    thread::sleep(Duration::from_secs(1));
    let started = Instant::now();
    push.stop();
    let took = started.elapsed();
    let written = flood.stop();
    let at_stop = refreshes.load(Ordering::SeqCst);

    assert!(
        at_stop * 2 < written,
        "the action must be slower than the flood: {at_stop} actions for {written} pushes"
    );
    assert!(
        took < Duration::from_secs(2),
        "stopping took {took:?} with {} pushes in the queue",
        written - at_stop
    );
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        refreshes.load(Ordering::SeqCst),
        at_stop,
        "an action ran after the stop returned"
    );
}
