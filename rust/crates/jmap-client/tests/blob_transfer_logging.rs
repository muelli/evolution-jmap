// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for raw blob upload and download (RFC 8620 Sections 6.1 and
//! 6.2, `mail.rs`). Both go through the session's `uploadUrl`/`downloadUrl`
//! templates, bypassing the JSON method-call path that already traces a
//! request and response body. Debugging a transfer needed to see the blob's
//! size, type, id and the HTTP status, never the bytes themselves.

use jmap_blocking::{Client, Credentials, limits};
use jmap_mock::{Blob, MockServer};
use jmap_proto::Id;
use jmap_tracing_capture::capture;
use tracing::Level;

type Captured = Vec<(Level, String, String)>;

fn field<'a>(captured: &'a Captured, name: &str) -> Vec<&'a str> {
    captured
        .iter()
        .filter(|(_, n, _)| n == name)
        .map(|(_, _, v)| v.as_str())
        .collect()
}

#[test]
fn uploading_a_blob_traces_its_size_type_and_the_assigned_id_but_never_its_content() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let data = b"a secret the log must never show".to_vec();

    let (result, captured) =
        capture(|| client.upload_blob(&account_id, "text/plain", data.clone()));
    let uploaded = result.expect("mock server accepts the upload");

    assert!(
        field(&captured, "size")
            .iter()
            .any(|v| v == &data.len().to_string()),
        "expected the traced upload to show the data size, got {captured:?}"
    );
    assert!(
        field(&captured, "content_type")
            .iter()
            .any(|v| v == &"text/plain"),
        "expected the traced upload to show the content type, got {captured:?}"
    );
    assert!(
        field(&captured, "status").iter().any(|v| v == &"201"),
        "expected a traced upload response status, got {captured:?}"
    );
    assert!(
        field(&captured, "blob_id")
            .iter()
            .any(|v| v == &uploaded.blob_id.as_str()),
        "expected the traced upload to show the assigned blob id, got {captured:?}"
    );
    for (_, name, value) in &captured {
        assert!(
            !value.contains("a secret the log must never show"),
            "field {name} leaked the blob content: {value}"
        );
    }
}

#[test]
fn downloading_a_blob_traces_its_id_and_size_but_never_its_content() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let blob_id = Id::new("b1");
    let data = b"downloaded bytes nobody should log".to_vec();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.blobs.insert(
            blob_id.clone(),
            Blob {
                content_type: "application/octet-stream".to_owned(),
                data: data.clone(),
            },
        );
    }
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let (result, captured) = capture(|| {
        client.download_blob(
            &account_id,
            &blob_id,
            "attachment.bin",
            limits::MAX_BLOB_BYTES,
        )
    });
    let downloaded = result.expect("mock server serves the seeded blob");
    assert_eq!(downloaded, data);

    assert!(
        field(&captured, "blob_id").iter().any(|v| v == &"b1"),
        "expected the traced download to show the blob id, got {captured:?}"
    );
    assert!(
        field(&captured, "size")
            .iter()
            .any(|v| v == &data.len().to_string()),
        "expected the traced download to show the downloaded size, got {captured:?}"
    );
    assert!(
        field(&captured, "status").iter().any(|v| v == &"200"),
        "expected a traced download response status, got {captured:?}"
    );
    for (_, name, value) in &captured {
        assert!(
            !value.contains("downloaded bytes nobody should log"),
            "field {name} leaked the blob content: {value}"
        );
    }
}
