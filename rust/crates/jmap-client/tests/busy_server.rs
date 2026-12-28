// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A server that refuses a request because too many requests of the user run
//! at the same time (`maxConcurrentRequests`, RFC 8620 §3.6.1).
//!
//! The limit counts the requests of all clients of the user. One client cannot
//! see the requests of the others, so it must wait and send its request again.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use jmap_blocking::transport::{
    CancelFlag, CancelScope, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_blocking::{Client, Credentials, Error};
use jmap_mock::MockServer;
use jmap_proto::contacts::ContactCard;
use serde_json::json;

const ALWAYS: usize = usize::MAX;

/// Refuses the next `refusals` requests. The server does not see them.
#[derive(Clone)]
struct BusyTransport {
    inner: Arc<UreqTransport>,
    limit: &'static str,
    /// Refuse only the requests whose URL has this text.
    only: &'static str,
    refusals: Arc<AtomicUsize>,
    refused: Arc<AtomicUsize>,
}

impl BusyTransport {
    fn new(limit: &'static str, refusals: usize) -> Self {
        Self {
            inner: Arc::new(UreqTransport::default()),
            limit,
            only: "",
            refusals: Arc::new(AtomicUsize::new(refusals)),
            refused: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn refuse(&self, count: usize) {
        self.refusals.store(count, Ordering::SeqCst);
        self.refused.store(0, Ordering::SeqCst);
    }

    fn refused(&self) -> usize {
        self.refused.load(Ordering::SeqCst)
    }
}

impl Transport for BusyTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let left = self.refusals.load(Ordering::SeqCst);
        if left == 0 || !request.url.contains(self.only) {
            return self.inner.execute(request);
        }
        if left != ALWAYS {
            self.refusals.store(left - 1, Ordering::SeqCst);
        }
        self.refused.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse {
            status: 400,
            content_type: Some("application/problem+json".to_owned()),
            body: serde_json::to_vec(&json!({
                "type": "urn:ietf:params:jmap:error:limit",
                "status": 400,
                "limit": self.limit,
            }))
            .unwrap(),
            final_url: request.url.to_owned(),
        })
    }
}

fn connect(server: &MockServer, transport: &BusyTransport) -> Client {
    Client::builder()
        .transport(transport.clone())
        .connect(server.origin(), Credentials::none())
        .expect("connect")
}

fn assert_limit(error: &Error, limit: &str) {
    match error {
        Error::Http {
            status: 400,
            problem: Some(problem),
        } => assert_eq!(problem.extra["limit"], limit),
        other => panic!("expected the refusal of the server, got {other:?}"),
    }
}

#[test]
fn a_login_waits_until_the_server_is_less_busy() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxConcurrentRequests", 3);
    connect(&server, &transport);
    assert_eq!(transport.refused(), 3);
}

#[test]
fn a_write_that_a_busy_server_refused_goes_out_again_and_applies_once() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxConcurrentRequests", 0);
    let client = connect(&server, &transport);
    let account = server.account_id();
    let book = server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account)
        .unwrap()
        .seed_address_book("Personal", true);

    transport.refuse(3);
    client
        .contact_create(
            &account,
            &ContactCard::simple(book, "Ada", "ada@example.org"),
        )
        .expect("the server did not process the refused requests");

    assert_eq!(transport.refused(), 3);
    assert_eq!(
        client
            .contact_list(&account, Default::default())
            .unwrap()
            .ids
            .len(),
        1
    );
}

#[test]
fn a_file_transfer_waits_until_the_server_is_less_busy() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxConcurrentUpload", 0);
    let client = connect(&server, &transport);
    let account = server.account_id();

    transport.refuse(2);
    let blob = client
        .upload_blob(&account, "text/plain", b"hello")
        .expect("the upload goes out again")
        .blob_id;
    assert_eq!(transport.refused(), 2);

    let transport = BusyTransport::new("maxConcurrentRequests", 0);
    let client = connect(&server, &transport);
    transport.refuse(2);
    let bytes = client
        .download_blob(&account, &blob, "a.txt", 100)
        .expect("the download goes out again");
    assert_eq!(bytes, b"hello");
    assert_eq!(transport.refused(), 2);
}

#[test]
fn a_request_over_a_different_limit_goes_out_once() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxSizeRequest", 0);
    let client = connect(&server, &transport);

    transport.refuse(ALWAYS);
    let error = client.address_books(&server.account_id()).unwrap_err();

    assert_limit(&error, "maxSizeRequest");
    assert_eq!(transport.refused(), 1);
}

#[test]
fn a_client_without_retries_reports_a_busy_server_at_once() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxConcurrentRequests", 0);
    let client = Client::builder()
        .transport(transport.clone())
        .max_rate_limit_retries(1)
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    transport.refuse(ALWAYS);
    let error = client.address_books(&server.account_id()).unwrap_err();

    assert_limit(&error, "maxConcurrentRequests");
    assert_eq!(transport.refused(), 1);
}

#[test]
fn a_server_that_stays_busy_gives_its_refusal_after_some_seconds() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxConcurrentRequests", 0);
    let client = connect(&server, &transport);

    transport.refuse(ALWAYS);
    let start = Instant::now();
    let error = client.address_books(&server.account_id()).unwrap_err();

    assert_limit(&error, "maxConcurrentRequests");
    assert_eq!(transport.refused(), 8);
    let waited = start.elapsed();
    assert!(waited >= Duration::from_secs(2), "gave up after {waited:?}");
}

#[test]
fn a_cancel_stops_the_wait_for_a_busy_server() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxConcurrentRequests", 0);
    let client = connect(&server, &transport);

    transport.refuse(ALWAYS);
    let cancel = CancelFlag::new();
    let canceller = cancel.clone();
    let watched = transport.clone();
    let thread = std::thread::spawn(move || {
        let start = Instant::now();
        while watched.refused() < 6 && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        canceller.cancel();
        Instant::now()
    });
    let _scope = CancelScope::install(&cancel);
    let result = client.address_books(&server.account_id());
    let ended = Instant::now();
    let cancelled = thread.join().unwrap();

    assert!(matches!(result, Err(Error::Cancelled)), "got {result:?}");
    // The sixth wait takes at least 800 ms.
    let late = ended.saturating_duration_since(cancelled);
    assert!(late < Duration::from_millis(700), "stopped after {late:?}");
}

#[test]
fn a_server_that_stays_busy_delays_a_loop_of_downloads_only_once() {
    let server = MockServer::builder().start();
    let transport = BusyTransport::new("maxConcurrentRequests", 0);
    let client = connect(&server, &transport);
    let account = server.account_id();
    let blob = client
        .upload_blob(&account, "text/plain", b"hello")
        .unwrap()
        .blob_id;

    transport.refuse(ALWAYS);
    for _ in 0..4 {
        let error = client
            .download_blob(&account, &blob, "a.txt", 100)
            .unwrap_err();
        assert_limit(&error, "maxConcurrentRequests");
    }
    assert_eq!(transport.refused(), 8 + 3);

    transport.refuse(0);
    let bytes = client.download_blob(&account, &blob, "a.txt", 100);
    assert_eq!(bytes.expect("the server is free again"), b"hello");

    // The answer ends the pause, so one refusal does not fail a request.
    transport.refuse(1);
    let bytes = client.download_blob(&account, &blob, "a.txt", 100);
    assert_eq!(bytes.expect("a short wait is enough"), b"hello");
}

/// The server counts uploads and requests on their own, so its answer to a
/// request says nothing about the uploads.
#[test]
fn an_answered_request_between_two_uploads_does_not_end_the_pause() {
    let server = MockServer::builder().start();
    let mut transport = BusyTransport::new("maxConcurrentUpload", 0);
    transport.only = "/upload/";
    let client = connect(&server, &transport);
    let account = server.account_id();

    transport.refuse(ALWAYS);
    for _ in 0..3 {
        client.address_books(&account).expect("not an upload");
        let error = client
            .upload_blob(&account, "text/plain", b"hello")
            .unwrap_err();
        assert_limit(&error, "maxConcurrentUpload");
    }
    assert_eq!(transport.refused(), 8 + 2);

    // The answer to an upload does end it.
    transport.refuse(0);
    let upload = || client.upload_blob(&account, "text/plain", b"hello");
    upload().expect("the server is free again");
    transport.refuse(1);
    upload().expect("a short wait is enough");
}
