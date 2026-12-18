// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the two Camel vfunc entry points that carry message
//! bytes across the process boundary: `message_source` (`get_message_sync`)
//! and `import_message` (`append_message_sync`). Neither logged a TRACE line
//! with its uid or mailbox id, or the size of the bytes it moved, so `trace`
//! could not show which message an append or a fetch was for. Like the blob
//! transfer logging of `jmap-client` (ROADMAP item 267(e)), this logs size
//! and identifiers only, never the message bytes themselves.

use jmap_mail_sync::Keywords;
use jmap_mock::EmailSeed;
use jmap_proto::Id;
use jmap_tracing_capture::{capture, has};
use tracing::Level;

mod common;
use common::Fixture;

impl Fixture {
    fn seed_message(&self, mailbox: &Id, subject: &str, body: &str) -> Id {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        account.seed_email(EmailSeed::new(
            mailbox.clone(),
            ("Bob", "bob@example.com"),
            subject,
            body,
            "2026-01-15T09:30:00Z",
        ))
    }
}

const MESSAGE: &[u8] = b"From: Bob <bob@example.com>\r\n\
To: Alice <alice@example.com>\r\n\
Subject: Lunch?\r\n\
Message-ID: <lunch@example.com>\r\n\
Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\
\r\n\
One o'clock at the usual place.\r\n";

#[test]
fn fetching_a_message_source_traces_the_uid_and_its_size_at_trace() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let uid = fixture.seed_message(&inbox, "Lunch?", "One o'clock at the usual place.");
    let sync = fixture.sync();

    let (source, captured) = capture(|| sync.message_source(&uid).unwrap());

    assert!(
        has(&captured, Level::TRACE, "uid", uid.as_ref()),
        "expected a TRACE uid field for get_message_sync, got {captured:?}"
    );
    let size = source.len().to_string();
    assert!(
        has(&captured, Level::TRACE, "size", &size),
        "expected a TRACE size field with the downloaded byte count, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .all(|(_, _, value)| !value.contains("One o'clock")),
        "the message body must never appear in a trace field, got {captured:?}"
    );
}

#[test]
fn importing_a_message_traces_the_mailbox_and_source_size_at_trace() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let sync = fixture.sync();

    let (_, captured) = capture(|| {
        sync.import_message(&inbox, MESSAGE.to_vec(), &Keywords::default(), None)
            .unwrap()
    });

    assert!(
        has(&captured, Level::TRACE, "mailbox_id", inbox.as_ref()),
        "expected a TRACE mailbox_id field for append_message_sync, got {captured:?}"
    );
    assert!(
        has(&captured, Level::TRACE, "size", &MESSAGE.len().to_string()),
        "expected a TRACE size field with the imported byte count, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .all(|(_, _, value)| !value.contains("usual place")),
        "the message body must never appear in a trace field, got {captured:?}"
    );
}
