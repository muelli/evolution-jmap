// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests `MailSync::find_exact_import_as` against a real JMAP server: the
//! server must list a message directly after its import, and give back the
//! exact bytes.
//!
//! To run it, see `docs/manual-test-live-server.md` and
//! `tests/live_server_received_at.rs`.

use jmap_mail_sync::{Keywords, MailSync};
use jmap_proto::mail::role;
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_test_support::{connect_for_write, unique_suffix};

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_import_is_found_by_its_exact_bytes() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let drafts = client
        .mailbox_get(&account_id)
        .unwrap()
        .list
        .into_iter()
        .find(|mailbox| mailbox.role.as_deref() == Some(role::DRAFTS))
        .and_then(|mailbox| mailbox.id)
        .expect("the write-test account needs a Drafts mailbox");
    let sync = MailSync::new(client, account_id.clone());
    let suffix = unique_suffix();
    let message = |hour: &str| {
        format!(
            "From: agent-mailfind@example.invalid\r\n\
             Message-ID: <agent-mailfind-{suffix}@example.invalid>\r\n\
             Subject: agent-mailfind-{suffix}\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             {hour} o'clock.\r\n"
        )
        .into_bytes()
    };
    let keywords: Keywords = ["$draft".to_owned()].into_iter().collect();
    let uid = sync
        .import_message(&drafts, message("One"), &keywords, None)
        .expect("imported");

    let same = sync.find_exact_import_as(&account_id, &drafts, &message("One"), None);
    let other = sync.find_exact_import_as(&account_id, &drafts, &message("Two"), None);
    sync.expunge_message(&uid, &drafts).expect("expunged");

    assert_eq!(same.expect("searched"), Some(uid));
    assert_eq!(other.expect("searched"), None);
}
