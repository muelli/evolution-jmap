// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify `maxSizeUpload` limits (RFC 8620 §6.1).
//! Use raw HTTP. `jmap-client` rejects oversize payloads on the client side.

use std::io::{Read, Write};
use std::net::TcpStream;

use jmap_mock::MockServer;

/// Post `body` to `/upload/<account>` and return `(status_line, response_body)`.
fn post_upload(server: &MockServer, body: &[u8]) -> (String, String) {
    let address = server
        .origin()
        .strip_prefix("http://")
        .expect("the mock serves plain HTTP")
        .to_owned();
    let mut stream = TcpStream::connect(&address).expect("connect to the mock");

    let head = format!(
        "POST /upload/{account} HTTP/1.1\r\n\
         Host: {address}\r\n\
         Content-Type: message/rfc822\r\n\
         Content-Length: {length}\r\n\
         Connection: close\r\n\
         \r\n",
        account = server.account_id().as_str(),
        length = body.len(),
    );
    stream.write_all(head.as_bytes()).expect("write headers");
    stream.write_all(body).expect("write body");
    stream.flush().expect("flush the request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("a response with a header block");
    let status = head.lines().next().expect("a status line").to_owned();
    (status, body.to_owned())
}

#[test]
fn an_upload_over_the_advertised_limit_is_refused_with_the_limit_it_broke() {
    let server = MockServer::builder().size_upload(1024).start();

    let (status, body) = post_upload(&server, &vec![b'x'; 1025]);

    assert!(status.contains("400"), "{status}");
    let problem: serde_json::Value = serde_json::from_str(&body).expect("problem details JSON");
    assert_eq!(problem["type"], "urn:ietf:params:jmap:error:limit");
    // RFC 8620 §3.6.1 requires limit errors to name the exceeded capability.
    assert_eq!(problem["limit"], "maxSizeUpload");

    let blobs_empty = server.with_account(server.account_id(), |account| account.blobs.is_empty());
    assert!(blobs_empty);
}

#[test]
fn an_upload_of_exactly_the_advertised_limit_is_taken() {
    let server = MockServer::builder().size_upload(1024).start();

    let (status, _) = post_upload(&server, &vec![b'x'; 1024]);

    assert!(status.contains("201"), "{status}");
    let blob_count = server.with_account(server.account_id(), |account| account.blobs.len());
    assert_eq!(
        blob_count, 1,
        "an upload of exactly the limit was not stored"
    );
}

#[test]
fn an_upload_over_the_limit_of_a_proxy_gets_a_413_with_no_problem_details() {
    let server = MockServer::builder().proxy_size_upload(1024).start();

    let (status, body) = post_upload(&server, &vec![b'x'; 1025]);
    assert!(status.contains("413"), "{status}");
    assert!(body.starts_with("<html>"), "{body}");

    let (status, _) = post_upload(&server, &vec![b'x'; 1024]);
    assert!(status.contains("201"), "{status}");
}
