// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests that a blob transfer that makes progress may take longer than the
//! total timeout, and that a transfer that stops still ends.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::{Client, Credentials, Error};
use jmap_proto::Id;
use serde_json::json;

const READ: Duration = Duration::from_millis(1000);
const TOTAL: Duration = Duration::from_millis(300);
const UPLOAD_BYTES: usize = 32 * 1024 * 1024;
/// A stalled transfer ends by this time, long before its blob total (over 30 s).
const STALLED: Duration = Duration::from_secs(10);

/// Serves a session whose blob URLs point to `blob_origin`.
fn session_origin(blob_origin: &str) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", server.server_addr());
    let session = json!({
        "username": "t@example.com",
        "apiUrl": format!("{origin}/api"),
        "downloadUrl": format!("{blob_origin}/d/{{accountId}}/{{blobId}}/{{name}}"),
        "uploadUrl": format!("{blob_origin}/u/{{accountId}}"),
        "eventSourceUrl": format!("{origin}/es/"),
        "state": "s1",
        "accounts": {"a": {"name": "t", "isPersonal": true, "isReadOnly": false,
            "accountCapabilities": {}}},
        "primaryAccounts": {"urn:ietf:params:jmap:core": "a"},
        "capabilities": {
            "urn:ietf:params:jmap:core": {
                "maxSizeUpload": 64 * 1024 * 1024, "maxConcurrentUpload": 4,
                "maxSizeRequest": 10_000_000, "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16, "maxObjectsInGet": 500,
                "maxObjectsInSet": 500, "collationAlgorithms": []
            }
        }
    });
    let body = serde_json::to_vec(&session).unwrap();
    thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let header =
                tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                    .unwrap();
            let _ =
                request.respond(tiny_http::Response::from_data(body.clone()).with_header(header));
        }
    });
    origin
}

/// Runs `handler` on each connection to a new listener; returns its origin.
fn blob_server(handler: fn(TcpStream)) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            thread::spawn(move || handler(stream));
        }
    });
    origin
}

fn client_for(blob_origin: &str) -> Client {
    let builder = Client::builder();
    #[cfg(feature = "websocket")]
    let builder = builder.use_websocket(false);
    builder
        .connect_timeout(READ)
        .read_timeout(READ)
        .timeout(TOTAL)
        .connect(&session_origin(blob_origin), Credentials::none())
        .unwrap()
}

/// Reads the request head; returns the body bytes that came with it.
fn read_head(stream: &mut TcpStream) -> usize {
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            return 0;
        }
        head.extend_from_slice(&buf[..n]);
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            return head.len() - end - 4;
        }
    }
}

/// Sends 800 KiB in steps of 100 KiB, 100 ms apart; stops after `steps`.
fn send_blob(mut stream: TcpStream, steps: usize) {
    read_head(&mut stream);
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 819200\r\n\r\n",
    );
    for _ in 0..steps {
        if stream.write_all(&[b'x'; 102_400]).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_secs(30));
}

/// Reads the upload at about 20 MiB/s; stops after `stop_after` bytes.
fn receive_upload(mut stream: TcpStream, stop_after: usize) {
    let mut got = read_head(&mut stream);
    let mut buf = vec![0u8; 1024 * 1024];
    while got < UPLOAD_BYTES {
        if got >= stop_after {
            thread::sleep(Duration::from_secs(30));
            return;
        }
        let want = (UPLOAD_BYTES - got).min(buf.len());
        match stream.read(&mut buf[..want]) {
            Ok(0) | Err(_) => return,
            Ok(n) => got += n,
        }
        thread::sleep(Duration::from_millis(50));
    }
    let body = format!(
        r#"{{"accountId":"a","blobId":"b1","type":"application/octet-stream","size":{UPLOAD_BYTES}}}"#
    );
    let _ = write!(
        stream,
        "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

fn download(client: &Client) -> Result<Vec<u8>, Error> {
    client.download_blob(&Id::new("a"), &Id::new("b1"), "blob.bin", 1024 * 1024)
}

#[test]
fn a_download_that_makes_progress_outlasts_the_total_timeout() {
    let client = client_for(&blob_server(|stream| send_blob(stream, 8)));
    let start = Instant::now();
    let result = download(&client);
    let elapsed = start.elapsed();
    assert_eq!(
        result.map(|bytes| bytes.len()).ok(),
        Some(819_200),
        "after {elapsed:?}"
    );
    assert!(elapsed > TOTAL, "the transfer took {elapsed:?}");
}

#[test]
fn a_download_that_stops_still_ends() {
    let client = client_for(&blob_server(|stream| send_blob(stream, 3)));
    let start = Instant::now();
    let result = download(&client);
    let elapsed = start.elapsed();
    assert!(matches!(result, Err(Error::Transport(_))), "{result:?}");
    assert!(elapsed < STALLED, "the stalled download took {elapsed:?}");
}

#[test]
fn an_upload_that_makes_progress_outlasts_the_total_timeout() {
    let client = client_for(&blob_server(|stream| {
        receive_upload(stream, usize::MAX);
    }));
    let start = Instant::now();
    let result = client.upload_blob(
        &Id::new("a"),
        "application/octet-stream",
        vec![b'y'; UPLOAD_BYTES],
    );
    let elapsed = start.elapsed();
    assert_eq!(
        result.map(|response| response.size).ok(),
        Some(UPLOAD_BYTES as u64),
        "after {elapsed:?}"
    );
    assert!(elapsed > TOTAL, "the transfer took {elapsed:?}");
}

#[test]
fn an_upload_that_stops_still_ends() {
    let client = client_for(&blob_server(|stream| {
        receive_upload(stream, 2 * 1024 * 1024);
    }));
    let start = Instant::now();
    let result = client.upload_blob(
        &Id::new("a"),
        "application/octet-stream",
        vec![b'y'; UPLOAD_BYTES],
    );
    let elapsed = start.elapsed();
    assert!(matches!(result, Err(Error::Transport(_))), "{result:?}");
    assert!(elapsed < STALLED, "the stalled upload took {elapsed:?}");
}
