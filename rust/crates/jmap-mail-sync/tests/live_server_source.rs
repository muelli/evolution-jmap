// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests `MailSync::message_source` against a real JMAP server. The Camel
//! folder of `jmap-mail` calls this function to get the raw RFC 5322 bytes
//! of a message for the reading pane.
//!
//! `jmap-mail-sync/tests/source.rs` tests this function against `jmap-mock`
//! only. This file is its live-server counterpart.
//!
//! ## Running it
//!
//! See `docs/manual-test-live-server.md`. Set `JMAP_LIVE_SERVER_URL`,
//! `JMAP_LIVE_SERVER_WRITE_USER` and `JMAP_LIVE_SERVER_WRITE_PASSWORD`, then:
//!
//! ```console
//! $ cargo test -p evolution-jmap-mail-sync --test live_server_source -- --ignored
//! ```
//!
//! This crate has no `live-server` feature. `#[ignore]` keeps the test out of
//! a plain `cargo test`.
//!
//! The test skips when `JMAP_LIVE_SERVER_WRITE_USER` is unset. It panics when
//! that variable is set but `JMAP_LIVE_SERVER_WRITE_PASSWORD` or
//! `JMAP_LIVE_SERVER_URL` is unset.

use jmap_mail_sync::{Keywords, ListedBlob, MailSync};
use jmap_proto::Id;
use jmap_proto::mail::role;
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_test_support::{connect_for_write, unique_suffix};

/// Imports a message into the Inbox and gets its raw bytes with
/// `MailSync::message_source`. The source must contain the subject header,
/// and the body must be after the first blank line. The test does not
/// compare all bytes. `tests/source.rs` does the same check against the mock.
/// The cleanup at the end runs only when all assertions pass.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn message_source_returns_the_exact_bytes_imported_against_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let inbox_id = client
        .mailbox_get(&account_id)
        .unwrap()
        .list
        .into_iter()
        .find(|mailbox| mailbox.role.as_deref() == Some(role::INBOX))
        .expect("the write-test account needs an Inbox")
        .id
        .expect("the server named the Inbox");

    let sync = MailSync::new(client, account_id.clone());

    let subject = format!("agent-mailsync-source-{}", unique_suffix());
    let message = format!(
        "From: agent-mailsync@example.invalid\r\n\
         To: agent-mailsync@example.invalid\r\n\
         Subject: {subject}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         It arrived through MailSync::message_source.\r\n"
    );

    let uid = sync
        .import_message(&inbox_id, message.into_bytes(), &Keywords::default(), None)
        .expect("Email/import failed against the real server");

    let source = sync
        .message_source(&uid)
        .expect("message_source failed against the real server");
    let source = String::from_utf8(source).expect("the server serves a text message");

    assert!(
        source.contains(&format!("Subject: {subject}")),
        "missing the imported subject: {source}"
    );
    assert!(
        source.contains("It arrived through MailSync::message_source."),
        "missing the imported body: {source}"
    );
    let (headers, body) = source
        .split_once("\r\n\r\n")
        .expect("a header/body split, same shape as the mock's own answer");
    assert!(
        !headers.contains("It arrived through"),
        "the body leaked into the header block: {source}"
    );
    assert!(
        body.contains("It arrived through MailSync::message_source."),
        "the body did not arrive whole: {body}"
    );

    // The blob id of a listing gives the same bytes, and a blob id that the
    // server does not know makes the client ask for the present one.
    let (_, listing) = sync.messages(&inbox_id).expect("the Inbox lists");
    let row = listing.iter().find(|row| row.uid == uid).expect("a row");
    let listed = row.blob_id.clone().expect("a blob id");
    let mut unknown = listed.as_str().to_owned();
    let last = unknown.pop().expect("an id is not empty");
    unknown.push(if last == 'a' { 'b' } else { 'a' });
    for id in [listed, Id::new(unknown), Id::new("agent-no-such-blob")] {
        let size = Some(row.size.into());
        let blob = ListedBlob { id, size };
        let again = sync
            .message_source_as(&account_id, &uid, Some(&blob))
            .unwrap_or_else(|error| panic!("{blob:?}: {error}"));
        assert_eq!(String::from_utf8_lossy(&again), source, "{blob:?}");
    }

    sync.expunge_message(&uid, &inbox_id)
        .expect("expunging the message failed against the real server");
}
