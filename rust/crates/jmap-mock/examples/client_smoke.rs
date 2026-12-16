// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Smoke test a JMAP client against the in-memory mock server.
//!
//! The client here is a plain HTTP request. Use the JMAP client under test instead.

use std::io::{Read, Write};
use std::net::TcpStream;

use jmap_mock::MockServer;
use serde_json::json;

/// Send one JMAP API request to the mock and return the HTTP response.
fn post(origin: &str, body: &serde_json::Value) -> String {
    let address = origin.strip_prefix("http://").expect("a plain HTTP origin");
    let payload = body.to_string();
    let mut stream = TcpStream::connect(address).expect("connect to the mock");
    write!(
        stream,
        "POST /jmap HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
    .expect("send the request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the response");
    response
}

fn main() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();

    let response = post(
        server.origin(),
        &json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
            "methodCalls": [["Mailbox/set", {
                "accountId": account_id,
                "create": {"m1": {"name": "Client example mailbox"}}
            }, "c1"]]
        }),
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");

    let created = server.with_account(account_id, |account| {
        account
            .mailboxes
            .iter()
            .any(|(_, mailbox)| mailbox.name == "Client example mailbox")
    });
    assert!(created, "the mock should store the created mailbox");
}
