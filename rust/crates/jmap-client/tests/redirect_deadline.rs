// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests that the total timeout bounds a call with all its redirects.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::transport::{HttpMethod, HttpRequest, Transport, TransportError, UreqTransport};

const HOP_DELAY: Duration = Duration::from_millis(200);
const HOPS: u32 = 8;
const TOTAL: Duration = Duration::from_millis(500);

/// Answers each request after `HOP_DELAY` with a redirect, the last one with 200.
fn slow_redirect_server(stop: Arc<AtomicBool>) -> (String, common::BoundedThread<()>) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", server.server_addr());
    let handle = common::BoundedThread::spawn("slow-redirect-server", move || {
        while !stop.load(Ordering::SeqCst) {
            let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(20)) else {
                continue;
            };
            let hop: u32 = request.url().trim_start_matches('/').parse().unwrap_or(0);
            thread::sleep(HOP_DELAY);
            let response = if hop < HOPS {
                let location = format!("/{}", hop + 1);
                tiny_http::Response::from_string("")
                    .with_status_code(302)
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Location"[..], location.as_bytes())
                            .unwrap(),
                    )
            } else {
                tiny_http::Response::from_string("done")
            };
            let _ = request.respond(response);
        }
    });
    (origin, handle)
}

fn call_through_redirects(blob_bytes: Option<u64>) -> (Result<u16, TransportError>, Duration) {
    let stop = common::stop_flag();
    let (origin, server) = slow_redirect_server(Arc::clone(&stop));
    let transport =
        UreqTransport::with_timeouts(Duration::from_secs(2), Duration::from_secs(2), TOTAL);
    let url = format!("{origin}/0");
    let request = HttpRequest {
        method: HttpMethod::Get,
        url: &url,
        headers: &[],
        body: None,
        cancel: None,
        max_response_bytes: 1024,
    };
    let start = Instant::now();
    let result = match blob_bytes {
        Some(bytes) => transport.execute_blob(request, bytes),
        None => transport.execute(request),
    };
    let elapsed = start.elapsed();
    stop.store(true, Ordering::SeqCst);
    server.finish_within(Duration::from_secs(5));
    (result.map(|response| response.status), elapsed)
}

#[test]
fn the_total_timeout_covers_all_redirect_hops() {
    let (result, elapsed) = call_through_redirects(None);
    assert!(
        result.is_err() && elapsed < TOTAL + HOP_DELAY * 2,
        "{HOPS} hops of {HOP_DELAY:?} with a total of {TOTAL:?}: {:?} after {elapsed:?}",
        result.map_err(|error| error.to_string())
    );
}

#[test]
fn a_blob_call_keeps_its_longer_total_across_redirect_hops() {
    // 64 KiB give 2 s more than the total.
    let (result, elapsed) = call_through_redirects(Some(64 * 1024));
    assert_eq!(
        result.map_err(|error| error.to_string()),
        Ok(200),
        "after {elapsed:?}"
    );
}
