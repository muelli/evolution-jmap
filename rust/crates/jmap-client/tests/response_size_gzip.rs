// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests that the response ceiling counts the inflated bytes of a gzip body.
//! Its own test binary, so the peak RSS it reads is its own.

use std::io::Write;
use std::time::Duration;

use jmap_blocking::transport::{HttpMethod, HttpRequest, Transport, TransportError, UreqTransport};

const INFLATED: usize = 64 * 1024 * 1024;
const CEILING: u64 = 512 * 1024;

/// Peak resident set size of this process in KiB.
fn peak_rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// 64 MiB of zeros, gzip-compressed to about 64 KiB.
fn gzip_bomb() -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    let chunk = vec![0; 1024 * 1024];
    for _ in 0..INFLATED / chunk.len() {
        encoder.write_all(&chunk).unwrap();
    }
    encoder.finish().unwrap()
}

#[test]
fn a_gzip_body_is_held_to_the_ceiling_after_it_is_inflated() {
    let gzip = gzip_bomb();
    assert!(
        (gzip.len() as u64) < CEILING,
        "the wire size is under the ceiling"
    );

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/blob", server.server_addr());
    std::thread::spawn(move || {
        if let Ok(request) = server.recv() {
            let header = tiny_http::Header::from_bytes("Content-Encoding", "gzip").unwrap();
            let _ = request.respond(tiny_http::Response::from_data(gzip).with_header(header));
        }
    });

    let before = peak_rss_kib();
    let result = UreqTransport::new(Duration::from_secs(10)).execute(HttpRequest {
        method: HttpMethod::Get,
        url: &url,
        headers: &[],
        body: None,
        cancel: None,
        max_response_bytes: CEILING,
    });
    let grown_kib = peak_rss_kib() - before;

    match result {
        Err(TransportError::ResponseTooLarge { limit }) => assert_eq!(limit, CEILING),
        Ok(response) => panic!("a body of {} bytes passed", response.body.len()),
        Err(other) => panic!("expected ResponseTooLarge, got {other:?}"),
    }
    assert!(
        grown_kib < 16 * 1024,
        "reading stops at the ceiling, but the peak RSS grew by {grown_kib} KiB"
    );
}
