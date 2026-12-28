// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests that `EventSourceSubscription::canceller` and
//! `WebSocketPushSubscription::canceller` wake blocked receivers immediately
//! and allow `stop()` to finish without waiting for a poll or backoff.

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::eventsource::{EventSourceItem, EventSourceSubscription, SharedHeaders};
use jmap_blocking::transport::CancelFlag;

#[test]
fn eventsource_canceller_wakes_blocked_receiver_on_live_stream() {
    let server = jmap_mock::MockServer::builder().start();
    let url = format!(
        "{}/eventsource?types=*&closeafter=no&ping=0",
        server.origin()
    );
    let mut sub =
        EventSourceSubscription::start(url, SharedHeaders::new(Vec::new()), CancelFlag::new());
    assert_eq!(
        sub.recv_item_timeout(Duration::from_secs(5)),
        Some(EventSourceItem::Connected)
    );

    let cancel = sub.canceller();
    let start = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(80));
            cancel();
        });
        assert_eq!(
            sub.recv_item_timeout(Duration::from_secs(10)),
            Some(EventSourceItem::Cancelled)
        );
    });
    assert!(sub.cancel_flag().is_cancelled());
    let stop_start = Instant::now();
    sub.stop();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "canceller did not wake recv_item_timeout at once: {:?}",
        start.elapsed()
    );
    assert!(
        stop_start.elapsed() < Duration::from_millis(200),
        "stop waited after canceller: {:?}",
        stop_start.elapsed()
    );
}

#[test]
fn eventsource_canceller_wakes_recv_timeout_during_backoff() {
    let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = closed.local_addr().expect("addr");
    drop(closed);
    let url = format!("http://{addr}/eventsource?types=*");

    let mut sub =
        EventSourceSubscription::start(url, SharedHeaders::new(Vec::new()), CancelFlag::new());
    let cancel = sub.canceller();
    let start = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(120));
            cancel();
        });
        assert_eq!(sub.recv_timeout(Duration::from_secs(10)), None);
    });
    assert!(sub.cancel_flag().is_cancelled());
    let stop_start = Instant::now();
    sub.stop();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "canceller did not wake recv_timeout during backoff: {:?}",
        start.elapsed()
    );
    assert!(
        stop_start.elapsed() < Duration::from_millis(200),
        "stop waited during backoff: {:?}",
        stop_start.elapsed()
    );
}

#[cfg(all(feature = "transport-ureq", feature = "websocket"))]
#[test]
fn websocket_push_canceller_wakes_blocked_receiver() {
    use jmap_blocking::{
        Client, Credentials, WebSocketPushItem, WebSocketPushSubscription, WebSocketPushTimeouts,
    };

    let server = jmap_mock::MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    let mut sub =
        WebSocketPushSubscription::start(&client, &["Email"], WebSocketPushTimeouts::default())
            .expect("start push");
    assert_eq!(
        sub.recv_item_timeout(Duration::from_secs(5)),
        Some(WebSocketPushItem::Connected)
    );

    let cancel = sub.canceller();
    let start = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(80));
            cancel();
        });
        assert_eq!(
            sub.recv_item_timeout(Duration::from_secs(10)),
            Some(WebSocketPushItem::Cancelled)
        );
    });
    assert!(sub.cancel_flag().is_cancelled());
    let stop_start = Instant::now();
    sub.stop();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "canceller did not wake websocket push receiver: {:?}",
        start.elapsed()
    );
    assert!(
        stop_start.elapsed() < Duration::from_millis(200),
        "stop waited after canceller: {:?}",
        stop_start.elapsed()
    );
}
