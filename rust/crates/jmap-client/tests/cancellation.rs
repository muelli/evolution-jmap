// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What stops a call that is already under way, and how the caller says so.
//!
//! A [`Client`] is built once and used for every operation an account performs,
//! but cancellation is not a property of an account; it is a property of the
//! *operation*, and it arrives from a caller who has no client to hand. Camel
//! and EDS both spell it the same way: a `GCancellable` passed into one sync
//! vfunc, meaning "stop the thing this call is doing". A flag handed to
//! [`ClientBuilder::cancel_flag`] cannot express that, because by the time the
//! second operation runs the first one's cancellable is gone.
//!
//! So a client observes two things, and these tests pin which one wins:
//! the flag installed for the length of one operation on the thread running it
//! ([`CancelScope`]), and, when no operation installed one, the flag the
//! client was built with.
//!
//! [`ClientBuilder::cancel_flag`]: jmap_blocking::ClientBuilder::cancel_flag

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use jmap_blocking::transport::{CancelFlag, CancelScope, observed};
use jmap_blocking::{Client, Credentials, Error};
use jmap_mock::MockServer;
use serde_json::json;

fn cancelled() -> CancelFlag {
    let flag = CancelFlag::new();
    flag.cancel();
    flag
}

/// The point of the whole mechanism: a caller that holds no client at all can
/// stop the call this thread is about to make.
#[test]
fn a_cancelled_scope_stops_the_call_this_thread_was_about_to_make() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");

    let scope = CancelScope::install(&cancelled());
    let outcome = client.echo(json!({"stop": true}));
    drop(scope);

    assert!(
        matches!(outcome, Err(Error::Cancelled)),
        "a call under a cancelled scope answered {outcome:?}"
    );
}

/// A scope is the operation's, not the account's: the next operation on the
/// same client is unaffected by the one the user stopped.
#[test]
fn the_scope_lasts_exactly_as_long_as_the_operation_holding_it() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");

    {
        let _scope = CancelScope::install(&cancelled());
        assert!(matches!(
            client.echo(json!({"n": 1})),
            Err(Error::Cancelled)
        ));
    }

    assert_eq!(
        client
            .echo(json!({"n": 1}))
            .expect("the next operation runs"),
        json!({"n": 1})
    );
}

/// A live flag is not a cancelled one: installing a scope is not itself a
/// refusal.
#[test]
fn a_scope_that_was_never_cancelled_stops_nothing() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");

    let _scope = CancelScope::install(&CancelFlag::new());
    assert_eq!(
        client.echo(json!({"on": true})).expect("not cancelled"),
        json!({"on": true})
    );
}

/// The precedence, and the reason for it: a client-wide flag that has latched
/// cancelled once, and with no way to unset it, would otherwise veto every
/// operation the account ever performs again, including the ones the user is
/// waiting on now. The operation's own cancellable is the more specific
/// statement and wins.
#[test]
fn an_operation_that_was_not_cancelled_runs_under_a_client_flag_that_latched() {
    let server = MockServer::builder().start();
    let account = CancelFlag::new();
    let client = Client::builder()
        .cancel_flag(account.clone())
        .connect(server.origin(), Credentials::none())
        .expect("connected");

    account.cancel();
    assert!(
        matches!(client.echo(json!({"n": 1})), Err(Error::Cancelled)),
        "with no scope, the flag the client was built with is what answers"
    );

    let _scope = CancelScope::install(&CancelFlag::new());
    assert_eq!(
        client
            .echo(json!({"n": 1}))
            .expect("the operation was not cancelled"),
        json!({"n": 1})
    );
}

/// The client-wide flag is still observed where nothing more specific was
/// said: the address book and calendar backends hand one to their client and
/// install no scope yet.
#[test]
fn a_client_with_no_scope_observes_the_flag_it_was_built_with() {
    let server = MockServer::builder().start();
    let account = CancelFlag::new();
    let client = Client::builder()
        .cancel_flag(account.clone())
        .connect(server.origin(), Credentials::none())
        .expect("connected");

    assert_eq!(
        client.echo(json!({"n": 1})).expect("not cancelled yet"),
        json!({"n": 1})
    );
    account.cancel();
    assert!(matches!(
        client.echo(json!({"n": 1})),
        Err(Error::Cancelled)
    ));
}

/// Vfuncs nest (a folder operation calls into its store), so an inner scope
/// must give the outer one back rather than leave the thread observing
/// nothing.
#[test]
fn an_inner_scope_gives_the_outer_one_back() {
    let outer = CancelFlag::new();
    let _outer_scope = CancelScope::install(&outer);
    {
        let _inner_scope = CancelScope::install(&CancelFlag::new());
        outer.cancel();
        assert!(
            !observed().expect("a scope is installed").is_cancelled(),
            "the inner operation observed the outer operation's cancellation"
        );
    }
    assert!(
        observed().expect("the outer scope is back").is_cancelled(),
        "the outer operation's own cancellation was lost"
    );
}

/// Camel drives one store from several threads at once. A scope is what the
/// thread running the operation observes, and says nothing about any other.
#[test]
fn a_scope_belongs_to_the_thread_that_installed_it() {
    let _scope = CancelScope::install(&cancelled());

    let (sender, receiver) = mpsc::channel();
    let other = common::BoundedThread::spawn("other-scope-thread", move || {
        sender
            .send(observed().is_some())
            .expect("the answer was sent");
    });
    other.join_timeout(Duration::from_secs(5));

    assert!(
        !receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("an answer from the other thread"),
        "another thread observed this thread's scope"
    );
}

/// An operation cancelled while in flight stops promptly and does not deliver
/// a late result.
#[test]
fn an_operation_cancelled_while_in_flight_stops_promptly_and_delivers_no_late_result() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().expect("local addr").port();
    let stop = common::stop_flag();
    let stop_srv = Arc::clone(&stop);
    let (post_arrived_tx, post_arrived_rx) = mpsc::channel();

    let server_handle = common::BoundedThread::spawn("cancel-in-flight-server", move || {
        while let Some(mut stream) =
            common::accept_bounded(&listener, &stop_srv, Duration::from_secs(5))
        {
            use std::io::{Read, Write};
            let mut buf = [0u8; 1024];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            if req.starts_with("GET /.well-known/jmap") {
                let session = serde_json::json!({
                    "capabilities": {
                        "urn:ietf:params:jmap:core": {
                            "maxSizeUpload": 50000000,
                            "maxConcurrentUpload": 4,
                            "maxSizeRequest": 10000000,
                            "maxConcurrentRequests": 4,
                            "maxCallsInRequest": 16,
                            "maxObjectsInGet": 500,
                            "maxObjectsInSet": 500,
                            "collationAlgorithms": ["i;ascii-casemap", "i;octet"]
                        }
                    },
                    "accounts": {
                        "a1": {
                            "name": "test@example.com",
                            "isPersonal": true,
                            "isReadOnly": false,
                            "accountCapabilities": {}
                        }
                    },
                    "primaryAccounts": {
                        "urn:ietf:params:jmap:core": "a1"
                    },
                    "username": "test@example.com",
                    "apiUrl": format!("http://127.0.0.1:{port}/api"),
                    "downloadUrl": format!("http://127.0.0.1:{port}/download/{{accountId}}/{{blobId}}/{{name}}"),
                    "uploadUrl": format!("http://127.0.0.1:{port}/upload/{{accountId}}"),
                    "eventSourceUrl": format!("http://127.0.0.1:{port}/eventsource"),
                    "state": "s-1"
                });
                let body = session.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if req.starts_with("POST /api") {
                // Signal that the request is strictly in flight before the
                // canceller fires, then hold the response so a late reply
                // arrives after cancellation.
                let _ = post_arrived_tx.send(());
                std::thread::sleep(Duration::from_millis(300));
                let body = serde_json::json!({
                    "methodResponses": [
                        ["Core/echo", {"late": true}, "c0"]
                    ],
                    "sessionState": "s-1"
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                break;
            }
        }
    });

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5))
        .connect(&format!("http://127.0.0.1:{port}"), Credentials::none())
        .expect("connected");

    let flag = CancelFlag::new();
    let flag_clone = flag.clone();
    let cancel_thread = common::BoundedThread::spawn("in-flight-canceller", move || {
        post_arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("POST /api arrived at server");
        std::thread::sleep(Duration::from_millis(20));
        flag_clone.cancel();
    });

    let start = std::time::Instant::now();
    let outcome = {
        let _scope = CancelScope::install(&flag);
        client.echo(serde_json::json!({"stop": true}))
    };
    let elapsed = start.elapsed();

    stop.store(true, Ordering::Release);
    cancel_thread.join_timeout(Duration::from_secs(5));
    server_handle.finish_within(Duration::from_secs(5));

    assert!(
        matches!(outcome, Err(Error::Cancelled)),
        "expected Error::Cancelled, got {outcome:?}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "in-flight cancellation must stop promptly, took {elapsed:?}"
    );
}

/// A cancelled scope must return `Error::Cancelled` before dialing a WebSocket
/// endpoint, rather than initiating a handshake on a cancelled operation.
#[cfg(feature = "websocket")]
#[test]
fn a_cancelled_scope_does_not_dial_websocket() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    let ws_listener = TcpListener::bind("127.0.0.1:0").expect("bind ws listener");
    let ws_port = ws_listener.local_addr().expect("ws addr").port();
    let ws_accepts = Arc::new(AtomicUsize::new(0));
    let ws_accepts_srv = Arc::clone(&ws_accepts);
    let stop = common::stop_flag();
    let stop_ws = Arc::clone(&stop);

    let ws_handle = common::BoundedThread::spawn("ws-listener", move || {
        while let Some(_stream) =
            common::accept_bounded(&ws_listener, &stop_ws, Duration::from_secs(5))
        {
            ws_accepts_srv.fetch_add(1, Ordering::SeqCst);
        }
    });

    let http_listener = TcpListener::bind("127.0.0.1:0").expect("bind http listener");
    let http_port = http_listener.local_addr().expect("http addr").port();
    let stop_http = Arc::clone(&stop);

    let http_handle = common::BoundedThread::spawn("http-session-server", move || {
        if let Some(mut stream) =
            common::accept_bounded(&http_listener, &stop_http, Duration::from_secs(5))
        {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let session = json!({
                "capabilities": {
                    "urn:ietf:params:jmap:core": {
                        "maxSizeUpload": 50000000,
                        "maxConcurrentUpload": 4,
                        "maxSizeRequest": 10000000,
                        "maxConcurrentRequests": 4,
                        "maxCallsInRequest": 16,
                        "maxObjectsInGet": 500,
                        "maxObjectsInSet": 500,
                        "collationAlgorithms": ["i;ascii-casemap", "i;octet"]
                    },
                    "urn:ietf:params:jmap:websocket": {
                        "url": format!("ws://127.0.0.1:{ws_port}/jmap/ws"),
                        "supportsPush": false
                    }
                },
                "accounts": {
                    "a1": {
                        "name": "test@example.com",
                        "isPersonal": true,
                        "isReadOnly": false,
                        "accountCapabilities": {}
                    }
                },
                "primaryAccounts": {
                    "urn:ietf:params:jmap:core": "a1"
                },
                "username": "test@example.com",
                "apiUrl": format!("http://127.0.0.1:{http_port}/api"),
                "downloadUrl": format!("http://127.0.0.1:{http_port}/download/{{accountId}}/{{blobId}}/{{name}}"),
                "uploadUrl": format!("http://127.0.0.1:{http_port}/upload/{{accountId}}"),
                "eventSourceUrl": format!("http://127.0.0.1:{http_port}/eventsource"),
                "state": "s-1"
            });
            let body = session.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let client = Client::builder()
        .use_websocket(true)
        .connect_timeout(Duration::from_secs(2))
        .read_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .connect(
            &format!("http://127.0.0.1:{http_port}"),
            Credentials::none(),
        )
        .expect("connected");

    let start = std::time::Instant::now();
    let outcome = {
        let _scope = CancelScope::install(&cancelled());
        client.echo(json!({"stop": true}))
    };
    let elapsed = start.elapsed();

    stop.store(true, Ordering::Release);
    http_handle.finish_within(Duration::from_secs(5));
    ws_handle.finish_within(Duration::from_secs(5));

    assert!(
        matches!(outcome, Err(Error::Cancelled)),
        "expected Error::Cancelled, got {outcome:?}"
    );
    assert_eq!(
        ws_accepts.load(Ordering::SeqCst),
        0,
        "a cancelled operation must not dial the WebSocket endpoint"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "pre-cancelled call must return immediately, took {elapsed:?}"
    );
}
