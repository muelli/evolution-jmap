// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cross-account email copy and move via `Blob/copy` (RFC 8620 Section 6.3)
//! and `Email/import` (RFC 8621 Section 4.8), including fallback, failure
//! isolation, `maxSizeUpload`, and wire byte savings.

use std::time::Duration;

use jmap_blocking::transport::{
    HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_blocking::{
    BlobTransferPath, CancelFlag, Client, Credentials, CrossAccountEmailTransfer, Error,
};
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;

struct TwoAccountFixture {
    server: MockServer,
    own_account: Id,
    shared_account: Id,
    own_inbox: Id,
    own_archive: Id,
    shared_inbox: Id,
    email_id: Id,
    raw_bytes: Vec<u8>,
}

fn setup_two_accounts(builder: MockServerBuilder, body: &str) -> TwoAccountFixture {
    let server = builder.start();
    let own_account = server.account_id();
    let shared_account = Id::new("shared-account");
    let raw_bytes = format!(
        "From: Alice <alice@example.com>\r\n\
         To: Bob <bob@example.com>\r\n\
         Subject: Cross-account message\r\n\
         Date: Thu, 15 Jan 2026 09:00:00 +0000\r\n\
         Message-ID: <cross-1@example.com>\r\n\
         \r\n\
         {body}\r\n"
    )
    .into_bytes();

    let (own_inbox, own_archive, shared_inbox, email_id) = {
        let state = server.state();
        let mut state = state.lock().unwrap();

        let own = state.account_mut(&own_account).unwrap();
        let own_inbox = own.seed_mailbox("Inbox", Some("inbox"));
        let own_archive = own.seed_mailbox("Archive", Some("archive"));
        let email_id = own.seed_email(
            EmailSeed::new(
                own_inbox.clone(),
                ("Alice", "alice@example.com"),
                "Cross-account message",
                body,
                "2026-01-15T09:00:00Z",
            )
            .keyword("$seen")
            .keyword("$flagged")
            .raw_source(raw_bytes.clone()),
        );

        let shared = state.add_account(shared_account.clone(), "Shared Mailbox");
        shared.is_personal = false;
        let shared_inbox = shared.seed_mailbox("Shared Inbox", Some("inbox"));

        (own_inbox, own_archive, shared_inbox, email_id)
    };

    TwoAccountFixture {
        server,
        own_account,
        shared_account,
        own_inbox,
        own_archive,
        shared_inbox,
        email_id,
        raw_bytes,
    }
}

#[test]
fn cross_account_copy_uses_blob_copy_and_preserves_source_and_metadata() {
    let fixture = setup_two_accounts(MockServer::builder(), "Hello shared team");
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();

    let outcome = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: false,
        })
        .expect("cross-account copy should succeed");

    assert_eq!(outcome.path, BlobTransferPath::BlobCopy);
    assert!(!outcome.source_removed);

    let calls = fixture.server.method_calls();
    assert!(calls.contains(&"Blob/copy".to_owned()), "calls: {calls:?}");
    assert!(
        calls.contains(&"Email/import".to_owned()),
        "calls: {calls:?}"
    );
    assert!(
        !calls.contains(&"Email/set".to_owned()),
        "copy must not modify or destroy source: {calls:?}"
    );

    // Source message stays intact.
    assert!(
        fixture
            .server
            .with_account(fixture.own_account.clone(), |acc| acc
                .emails
                .get(&fixture.email_id)
                .is_some()),
        "source email must remain after copy"
    );

    // Destination message has exact bytes, keywords, mailbox, and receivedAt.
    let imported = client
        .email_get(
            &fixture.shared_account,
            std::slice::from_ref(&outcome.imported_email_id),
            Some(&["id", "blobId", "mailboxIds", "keywords", "receivedAt"]),
        )
        .expect("fetch imported email");
    assert_eq!(imported.len(), 1);
    let email = &imported[0];
    assert_eq!(
        email
            .mailbox_ids
            .as_ref()
            .and_then(|ids| ids.get(&fixture.shared_inbox)),
        Some(&true)
    );
    let keywords = email.keywords.as_ref().expect("keywords preserved");
    assert_eq!(keywords.get("$seen"), Some(&true));
    assert_eq!(keywords.get("$flagged"), Some(&true));
    assert_eq!(
        email.received_at.as_ref().map(|d| d.as_str()),
        Some("2026-01-15T09:00:00Z")
    );

    let dest_blob_id = email.blob_id.as_ref().expect("imported blobId");
    let copied_bytes = client
        .download_blob(&fixture.shared_account, dest_blob_id, "copied.eml", 65_536)
        .expect("download copied email blob");
    assert_eq!(copied_bytes, fixture.raw_bytes);
}

#[test]
fn cross_account_move_destroys_source_only_after_import_succeeds() {
    let fixture = setup_two_accounts(MockServer::builder(), "Move me to shared");
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();

    let outcome = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("cross-account move should succeed");

    assert_eq!(outcome.path, BlobTransferPath::BlobCopy);
    assert!(outcome.source_removed);

    let calls = fixture.server.method_calls();
    let blob_copy_pos = calls
        .iter()
        .position(|c| c == "Blob/copy")
        .expect("Blob/copy called");
    let import_pos = calls
        .iter()
        .position(|c| c == "Email/import")
        .expect("Email/import called");
    let set_pos = calls
        .iter()
        .position(|c| c == "Email/set")
        .expect("Email/set destroy called");
    assert!(blob_copy_pos < import_pos, "order: {calls:?}");
    assert!(import_pos < set_pos, "order: {calls:?}");

    assert!(
        fixture
            .server
            .with_account(fixture.own_account.clone(), |acc| acc
                .emails
                .get(&fixture.email_id)
                .is_none()),
        "source email must be destroyed after move"
    );
    assert!(
        fixture
            .server
            .with_account(fixture.shared_account.clone(), |acc| acc
                .emails
                .get(&outcome.imported_email_id)
                .is_some()),
        "destination email must exist after move"
    );
}

#[test]
fn cross_account_move_from_shared_account_into_own_account() {
    let fixture = setup_two_accounts(MockServer::builder(), "Initial");
    let shared_raw =
        b"From: Shared <shared@example.com>\r\nSubject: From shared\r\n\r\nPayload\r\n".to_vec();
    let shared_email_id =
        fixture
            .server
            .with_account_mut(fixture.shared_account.clone(), |shared| {
                shared.seed_email(
                    EmailSeed::new(
                        fixture.shared_inbox.clone(),
                        ("Shared", "shared@example.com"),
                        "From shared",
                        "Payload",
                        "2026-01-16T10:00:00Z",
                    )
                    .raw_source(shared_raw.clone()),
                )
            });

    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();
    let outcome = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.shared_account.clone(),
            to_account_id: fixture.own_account.clone(),
            email_id: shared_email_id.clone(),
            from_mailbox_id: Some(fixture.shared_inbox.clone()),
            to_mailbox_id: fixture.own_archive.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("move from shared to own should succeed");

    assert_eq!(outcome.path, BlobTransferPath::BlobCopy);
    assert!(outcome.source_removed);
    assert!(
        fixture
            .server
            .with_account(fixture.shared_account.clone(), |acc| acc
                .emails
                .get(&shared_email_id)
                .is_none()),
        "shared source email must be destroyed"
    );
    let dest = client
        .email_get(
            &fixture.own_account,
            std::slice::from_ref(&outcome.imported_email_id),
            Some(&["id", "blobId", "mailboxIds"]),
        )
        .unwrap();
    assert_eq!(dest.len(), 1);
    let downloaded = client
        .download_blob(
            &fixture.own_account,
            dest[0].blob_id.as_ref().unwrap(),
            "moved.eml",
            4096,
        )
        .unwrap();
    assert_eq!(downloaded, shared_raw);
}

#[test]
fn cross_account_move_only_unfiles_when_source_is_in_multiple_mailboxes() {
    let fixture = setup_two_accounts(MockServer::builder(), "Multi-mailbox message");
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();

    // Put the source message in own_archive as well as own_inbox.
    client
        .email_update(
            &fixture.own_account,
            &fixture.email_id,
            serde_json::json!({
                format!("mailboxIds/{}", fixture.own_archive): true
            }),
        )
        .expect("add second mailbox");

    let outcome = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("cross-account move from one of two mailboxes should succeed");

    assert!(outcome.source_removed);
    // The source email stays in own_archive, and is removed from own_inbox.
    let remaining = client
        .email_get(
            &fixture.own_account,
            std::slice::from_ref(&fixture.email_id),
            Some(&["id", "mailboxIds"]),
        )
        .unwrap();
    assert_eq!(
        remaining.len(),
        1,
        "must not destroy email still in Archive"
    );
    let mailboxes = remaining[0].mailbox_ids.as_ref().unwrap();
    assert!(!mailboxes.contains_key(&fixture.own_inbox));
    assert_eq!(mailboxes.get(&fixture.own_archive), Some(&true));
}

/// Each `Email/get` answer loses `mailboxIds`, as from a faulty server.
struct WithoutMailboxIds(UreqTransport);

impl Transport for WithoutMailboxIds {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let mut response = self.0.execute(request)?;
        if let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(&response.body) {
            let calls = body
                .get_mut("methodResponses")
                .and_then(|v| v.as_array_mut());
            for call in calls.into_iter().flatten() {
                if call[0] != "Email/get" {
                    continue;
                }
                for email in call[1]["list"].as_array_mut().into_iter().flatten() {
                    if let Some(email) = email.as_object_mut() {
                        email.remove("mailboxIds");
                    }
                }
            }
            response.body = serde_json::to_vec(&body).expect("JSON serialises");
        }
        Ok(response)
    }
}

#[test]
fn cross_account_move_without_the_source_mailboxes_destroys_nothing() {
    let fixture = setup_two_accounts(MockServer::builder(), "Multi-mailbox message");
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();
    client
        .email_update(
            &fixture.own_account,
            &fixture.email_id,
            serde_json::json!({
                format!("mailboxIds/{}", fixture.own_archive): true
            }),
        )
        .expect("add second mailbox");
    let faulty = Client::builder()
        .transport(WithoutMailboxIds(UreqTransport::new(Duration::from_secs(
            10,
        ))))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();

    let moved = faulty.transfer_email_between_accounts(&CrossAccountEmailTransfer {
        from_account_id: fixture.own_account.clone(),
        to_account_id: fixture.shared_account.clone(),
        email_id: fixture.email_id.clone(),
        from_mailbox_id: Some(fixture.own_inbox.clone()),
        to_mailbox_id: fixture.shared_inbox.clone(),
        keywords: None,
        received_at: None,
        delete_original: true,
    });

    let remaining = client
        .email_get(
            &fixture.own_account,
            std::slice::from_ref(&fixture.email_id),
            Some(&["id", "mailboxIds"]),
        )
        .unwrap();
    assert_eq!(
        remaining.len(),
        1,
        "the move destroyed the message in Archive ({:?})",
        moved.map(|outcome| outcome.source_removed)
    );
}

#[test]
fn cross_account_blob_copy_sends_far_fewer_bytes_than_download_upload_fallback() {
    let large_body = "A".repeat(64 * 1024);

    let copy_fixture = setup_two_accounts(MockServer::builder(), &large_body);
    let copy_client = Client::connect(copy_fixture.server.origin(), Credentials::none()).unwrap();
    copy_fixture.server.reset_request_bytes_received();

    let copy_outcome = copy_client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: copy_fixture.own_account.clone(),
            to_account_id: copy_fixture.shared_account.clone(),
            email_id: copy_fixture.email_id.clone(),
            from_mailbox_id: Some(copy_fixture.own_inbox.clone()),
            to_mailbox_id: copy_fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("Blob/copy transfer should succeed");
    let blob_copy_bytes = copy_fixture.server.request_bytes_received();

    let fallback_fixture = setup_two_accounts(
        MockServer::builder().refuse_blob_copy("forbidden"),
        &large_body,
    );
    let fallback_client =
        Client::connect(fallback_fixture.server.origin(), Credentials::none()).unwrap();
    fallback_fixture.server.reset_request_bytes_received();

    let fallback_outcome = fallback_client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fallback_fixture.own_account.clone(),
            to_account_id: fallback_fixture.shared_account.clone(),
            email_id: fallback_fixture.email_id.clone(),
            from_mailbox_id: Some(fallback_fixture.own_inbox.clone()),
            to_mailbox_id: fallback_fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("fallback transfer should succeed");
    let fallback_bytes = fallback_fixture.server.request_bytes_received();

    assert_eq!(copy_outcome.path, BlobTransferPath::BlobCopy);
    assert_eq!(
        fallback_outcome.path,
        BlobTransferPath::DownloadUploadFallback
    );
    assert!(
        blob_copy_bytes < 4_096,
        "Blob/copy path should send only small JMAP JSON calls, sent {blob_copy_bytes} bytes"
    );
    assert!(
        fallback_bytes > 65_536,
        "fallback path must upload the 64 KiB message body, sent {fallback_bytes} bytes"
    );
    assert!(
        blob_copy_bytes * 10 < fallback_bytes,
        "expected >=10x client upload byte savings: blob_copy={blob_copy_bytes}, fallback={fallback_bytes}"
    );
}

/// Each download ends before the last bytes, as when the connection closes
/// early and the response has no `Content-Length`.
struct ShortDownloads(UreqTransport);

impl Transport for ShortDownloads {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let download = request.url.contains("/download/");
        let mut response = self.0.execute(request)?;
        if download {
            response.body.truncate(response.body.len() / 2);
        }
        Ok(response)
    }
}

#[test]
fn cross_account_move_with_a_short_download_changes_nothing() {
    let fixture = setup_two_accounts(
        MockServer::builder().refuse_blob_copy("forbidden"),
        "A text that must arrive complete",
    );
    let client = Client::builder()
        .transport(ShortDownloads(UreqTransport::new(Duration::from_secs(10))))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();

    let moved = client.transfer_email_between_accounts(&CrossAccountEmailTransfer {
        from_account_id: fixture.own_account.clone(),
        to_account_id: fixture.shared_account.clone(),
        email_id: fixture.email_id.clone(),
        from_mailbox_id: Some(fixture.own_inbox.clone()),
        to_mailbox_id: fixture.shared_inbox.clone(),
        keywords: None,
        received_at: None,
        delete_original: true,
    });

    let count = |account: &Id| {
        fixture
            .server
            .with_account(account.clone(), |account| account.emails.iter().count())
    };
    assert_eq!(count(&fixture.own_account), 1, "the original stays");
    assert_eq!(count(&fixture.shared_account), 0, "no part of it is stored");
    assert!(matches!(moved, Err(Error::Transport(_))), "{moved:?}");
}

#[test]
fn cross_account_transfer_falls_back_when_blob_copy_is_refused() {
    for error_type in ["forbidden", "unknownMethod"] {
        let fixture = setup_two_accounts(
            MockServer::builder().refuse_blob_copy(error_type),
            "Refusal fallback payload",
        );
        let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();

        let outcome = client
            .transfer_email_between_accounts(&CrossAccountEmailTransfer {
                from_account_id: fixture.own_account.clone(),
                to_account_id: fixture.shared_account.clone(),
                email_id: fixture.email_id.clone(),
                from_mailbox_id: Some(fixture.own_inbox.clone()),
                to_mailbox_id: fixture.shared_inbox.clone(),
                keywords: None,
                received_at: None,
                delete_original: true,
            })
            .unwrap_or_else(|e| panic!("fallback on {error_type} failed: {e:?}"));

        assert_eq!(outcome.path, BlobTransferPath::DownloadUploadFallback);
        assert!(outcome.source_removed);

        let downloaded = client
            .download_blob(
                &fixture.shared_account,
                &outcome.destination_blob_id,
                "fallback.eml",
                65_536,
            )
            .unwrap();
        assert_eq!(downloaded, fixture.raw_bytes);
        assert!(
            fixture
                .server
                .with_account(fixture.own_account.clone(), |acc| acc
                    .emails
                    .get(&fixture.email_id)
                    .is_none()),
            "source removed after fallback move ({error_type})"
        );
    }
}

#[test]
fn cross_account_transfer_falls_back_when_blob_copy_returns_not_copied() {
    let fixture = setup_two_accounts(
        MockServer::builder().blob_copy_not_copied("forbidden"),
        "notCopied fallback payload",
    );
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();

    let outcome = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("fallback on notCopied should succeed");

    assert_eq!(outcome.path, BlobTransferPath::DownloadUploadFallback);
    assert!(outcome.source_removed);

    let downloaded = client
        .download_blob(
            &fixture.shared_account,
            &outcome.destination_blob_id,
            "not-copied.eml",
            65_536,
        )
        .unwrap();
    assert_eq!(downloaded, fixture.raw_bytes);
}

#[test]
fn cross_account_move_keeps_source_when_email_import_fails() {
    let fixture = setup_two_accounts(
        MockServer::builder().reject_email_import("overQuota"),
        "Must not be lost when import fails",
    );
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();

    let err = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect_err("move must fail when Email/import is rejected");

    match err {
        Error::Set(set_error) => assert_eq!(set_error.error_type, "overQuota"),
        other => panic!("expected Error::Set(overQuota), got {other:?}"),
    }

    let calls = fixture.server.method_calls();
    assert!(
        !calls.contains(&"Email/set".to_owned()),
        "must never call Email/set destroy when Email/import failed: {calls:?}"
    );
    assert!(
        fixture
            .server
            .with_account(fixture.own_account.clone(), |acc| acc
                .emails
                .get(&fixture.email_id)
                .is_some()),
        "source email must remain intact when Email/import fails"
    );
}

#[test]
fn cross_account_transfer_succeeds_over_max_size_upload_via_blob_copy() {
    let large_body = "B".repeat(16 * 1024);
    let fixture = setup_two_accounts(MockServer::builder().size_upload(4_096), &large_body);
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();

    let outcome = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("Blob/copy must succeed even when message exceeds maxSizeUpload");

    assert_eq!(outcome.path, BlobTransferPath::BlobCopy);
    assert!(outcome.source_removed);
}

#[test]
fn cross_account_transfer_rejects_over_max_size_upload_on_fallback_without_losing_source() {
    let large_body = "C".repeat(16 * 1024);
    let fixture = setup_two_accounts(
        MockServer::builder()
            .size_upload(4_096)
            .refuse_blob_copy("forbidden"),
        &large_body,
    );
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();
    fixture.server.reset_request_bytes_received();

    let err = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect_err("fallback over maxSizeUpload must fail with TooLarge");

    match err {
        Error::TooLarge { size, limit } => {
            assert_eq!(limit, 4_096);
            assert!(size > 4_096, "expected size > 4096, got {size}");
        }
        other => panic!("expected Error::TooLarge, got {other:?}"),
    }

    assert!(
        fixture.server.request_bytes_received() < 4_096,
        "client must not upload an oversized body: sent {} bytes",
        fixture.server.request_bytes_received()
    );
    assert!(
        fixture
            .server
            .with_account(fixture.own_account.clone(), |acc| acc
                .emails
                .get(&fixture.email_id)
                .is_some()),
        "source email must remain untouched after TooLarge failure"
    );
}

#[test]
fn cross_account_transfer_propagates_unauthorized_without_fallback() {
    let fixture = setup_two_accounts(
        MockServer::builder().bearer_token("tok-1"),
        "Auth boundary check",
    );
    let client = Client::connect(fixture.server.origin(), Credentials::bearer("tok-1")).unwrap();
    // Allow Email/get to succeed (1 call), then expire token before Blob/copy.
    fixture.server.expire_bearer_token_after(1);

    let err = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect_err("HTTP 401 on Blob/copy must propagate");

    assert!(
        err.is_unauthorized(),
        "expected HTTP 401 unauthorized, got {err:?}"
    );
    assert_eq!(
        fixture.server.unauthorized_responses(),
        1,
        "must not attempt fallback download/upload after 401"
    );
}

#[test]
fn cross_account_transfer_propagates_cancellation_without_fallback() {
    let fixture = setup_two_accounts(MockServer::builder(), "Cancel check");
    let flag = CancelFlag::new();
    let client = Client::builder()
        .cancel_flag(flag.clone())
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    flag.cancel();

    let err = client
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: fixture.own_account.clone(),
            to_account_id: fixture.shared_account.clone(),
            email_id: fixture.email_id.clone(),
            from_mailbox_id: Some(fixture.own_inbox.clone()),
            to_mailbox_id: fixture.shared_inbox.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect_err("cancelled transfer must return Error::Cancelled");

    assert!(
        matches!(err, Error::Cancelled),
        "expected Error::Cancelled, got {err:?}"
    );
    assert!(
        fixture.server.method_calls().is_empty(),
        "cancelled transfer must not issue JMAP calls"
    );
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn live_shared_mailbox_cross_account_transfer() {
    use jmap_proto::mail::{EmailImport, Mailbox};
    use jmap_proto::session::{CAPABILITY_MAIL, CAPABILITY_PRINCIPALS};

    let Ok(url) = std::env::var("JMAP_LIVE_SERVER_URL") else {
        eprintln!("JMAP_LIVE_SERVER_URL not set; skipping live cross-account transfer test");
        return;
    };
    let (Ok(owner_user), Ok(owner_pw)) = (
        std::env::var("JMAP_LIVE_SERVER_WRITE_USER"),
        std::env::var("JMAP_LIVE_SERVER_WRITE_PASSWORD"),
    ) else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping");
        return;
    };
    let (Ok(recipient_user), Ok(recipient_pw)) = (
        std::env::var("JMAP_LIVE_SERVER_RECIPIENT_USER"),
        std::env::var("JMAP_LIVE_SERVER_RECIPIENT_PASSWORD"),
    ) else {
        eprintln!("JMAP_LIVE_SERVER_RECIPIENT_USER/_PASSWORD not set; skipping");
        return;
    };

    let rebase = std::env::var("JMAP_LIVE_SERVER_REBASE_URLS").is_ok_and(|value| value != "0");
    let owner = Client::builder()
        .rebase_urls_to_origin(rebase)
        .connect(&url, Credentials::basic(&owner_user, &owner_pw))
        .expect("connect owner");
    let recipient_initial = Client::builder()
        .rebase_urls_to_origin(rebase)
        .connect(&url, Credentials::basic(&recipient_user, &recipient_pw))
        .expect("connect recipient");
    let owner_account = owner
        .primary_account(CAPABILITY_MAIL)
        .expect("owner mail account");
    let recipient_principal_account = recipient_initial
        .primary_account(CAPABILITY_PRINCIPALS)
        .expect("recipient principals account");
    let recipient_principal_id = recipient_initial
        .current_user_principal_id(&recipient_principal_account)
        .expect("currentUserPrincipalId")
        .expect("recipient has currentUserPrincipalId");

    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let shared_mb = owner
        .mailbox_create(
            &owner_account,
            &Mailbox::new(format!("agent-blobcopy-shared-{suffix}")),
        )
        .expect("create shared mailbox");
    let shared_mb_id = shared_mb.id.expect("shared mailbox id");

    owner
        .mailbox_update(
            &owner_account,
            &shared_mb_id,
            serde_json::json!({
                format!("shareWith/{}", recipient_principal_id): {
                    "mayReadItems": true,
                    "mayAddItems": true,
                    "mayRemoveItems": true,
                    "maySetSeen": true,
                    "maySetKeywords": true,
                    "mayCreateChild": false,
                    "mayRename": false,
                    "mayDelete": false,
                    "maySubmit": false
                }
            }),
        )
        .expect("grant shared mailbox rights");

    let payload = format!(
        "From: {owner_user}\r\n\
         To: {recipient_user}\r\n\
         Subject: Live Blob/copy test {suffix}\r\n\
         Date: Tue, 01 Dec 2026 12:00:00 +0000\r\n\
         Message-ID: <blobcopy-live-{suffix}@example.invalid>\r\n\
         \r\n\
         {}\r\n",
        "X".repeat(16 * 1024)
    )
    .into_bytes();

    let uploaded = owner
        .upload_blob(&owner_account, "message/rfc822", payload.clone())
        .expect("owner upload_blob");
    let seeded = owner
        .email_import(
            &owner_account,
            &EmailImport::new(uploaded.blob_id, shared_mb_id.clone())
                .keyword("$seen")
                .keyword("$flagged"),
        )
        .expect("owner email_import");
    let seeded_id = seeded.id.expect("seeded email id");

    // Reconnect recipient so its session lists the newly shared account.
    let recipient = Client::builder()
        .rebase_urls_to_origin(rebase)
        .connect(&url, Credentials::basic(&recipient_user, &recipient_pw))
        .expect("reconnect recipient");
    let recipient_account = recipient
        .primary_account(CAPABILITY_MAIL)
        .expect("recipient mail account");
    let dest_mb = recipient
        .mailbox_create(
            &recipient_account,
            &Mailbox::new(format!("agent-blobcopy-dest-{suffix}")),
        )
        .expect("create recipient destination mailbox");
    let dest_mb_id = dest_mb.id.expect("recipient destination mailbox id");

    // Direction 1: Shared -> Own (move).
    let shared_to_own = recipient
        .transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: owner_account.clone(),
            to_account_id: recipient_account.clone(),
            email_id: seeded_id.clone(),
            from_mailbox_id: Some(shared_mb_id.clone()),
            to_mailbox_id: dest_mb_id.clone(),
            keywords: None,
            received_at: None,
            delete_original: true,
        })
        .expect("Shared -> Own move must succeed");
    eprintln!(
        "LIVE Shared -> Own move outcome: path={:?} imported_id={} source_removed={}",
        shared_to_own.path, shared_to_own.imported_email_id, shared_to_own.source_removed
    );
    assert_eq!(
        shared_to_own.path,
        BlobTransferPath::BlobCopy,
        "Shared -> Own move should succeed via Blob/copy on a server advertising Blob/copy"
    );
    assert!(shared_to_own.source_removed);

    let dest_bytes = recipient
        .download_blob(
            &recipient_account,
            &shared_to_own.destination_blob_id,
            "moved.eml",
            65_536,
        )
        .expect("download moved email from own account");
    assert_eq!(dest_bytes, payload);

    let remaining_owner = owner
        .email_get(
            &owner_account,
            std::slice::from_ref(&seeded_id),
            Some(&["id", "mailboxIds"]),
        )
        .expect("check owner source email");
    assert!(
        remaining_owner.is_empty(),
        "moved email should be destroyed in owner account, got: {remaining_owner:?}"
    );

    // Direction 2: Own -> Shared (copy) to observe live server behaviour.
    let own_to_shared = recipient.transfer_email_between_accounts(&CrossAccountEmailTransfer {
        from_account_id: recipient_account.clone(),
        to_account_id: owner_account.clone(),
        email_id: shared_to_own.imported_email_id.clone(),
        from_mailbox_id: Some(dest_mb_id.clone()),
        to_mailbox_id: shared_mb_id.clone(),
        keywords: None,
        received_at: None,
        delete_original: false,
    });
    eprintln!("LIVE Own -> Shared copy result: {own_to_shared:?}");

    // Cleanup both accounts.
    let _ = recipient.email_destroy(&recipient_account, &shared_to_own.imported_email_id);
    if let Ok(ref copied) = own_to_shared {
        let _ = owner.email_destroy(&owner_account, &copied.imported_email_id);
    }
    let _ = recipient.mailbox_destroy(&recipient_account, &dest_mb_id);
    let _ = owner.mailbox_destroy(&owner_account, &shared_mb_id);
}
