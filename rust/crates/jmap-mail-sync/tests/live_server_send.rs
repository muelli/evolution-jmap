// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests `MailSync::send_message` against a real JMAP server, with delivery
//! to a second account on the same server. `CamelTransport::send_sync` calls
//! this function.
//!
//! `send_email_delivers_to_a_second_account_on_the_real_server` in
//! `jmap-client/tests/live_server.rs` tests `Client::send_email` (`Email/set`
//! and `EmailSubmission/set`) with delivery to a second account. It does not
//! test `MailSync::send_message`: the upload, staging and submission through
//! `import_message`, the identity lookup of `MailSync::sender_for`, and the
//! Drafts and Sent selection of `MailSync::outgoing_mailboxes`.
//! `jmap-mail-sync/tests/send.rs` tests these against `jmap-mock` only. This
//! file is their live-server counterpart, with the same two-account setup as
//! the `jmap-client` send test.
//!
//! The first test also checks the premise of `Outgoing::accepted_patch` (see
//! `jmap-mail-sync/src/send.rs`). When the server accepts the submission, it
//! must also apply the `onSuccessUpdateEmail` patch of `$draft`, `$seen` and
//! `mailboxIds`. Thus the test lists the Drafts and Sent mailboxes of the
//! sender after the send. In `tests/send.rs`, this test does the same check
//! against `jmap-mock`:
//! `a_sent_message_leaves_the_mailbox_it_was_staged_in_for_the_one_it_is_filed_in`.
//!
//! The second test checks the reason for `Outgoing::envelope`: Stalwart must
//! deliver to `envelope.rcptTo` when no header contains the recipient address,
//! as for a Bcc recipient. In the first test, the envelope recipient is also
//! the `To` recipient.
//!
//! ## Running it
//!
//! See `docs/manual-test-live-server.md`, steps 3 and 3a. Set
//! `JMAP_LIVE_SERVER_URL`, `JMAP_LIVE_SERVER_WRITE_USER`,
//! `JMAP_LIVE_SERVER_WRITE_PASSWORD`, `JMAP_LIVE_SERVER_RECIPIENT_USER` and
//! `JMAP_LIVE_SERVER_RECIPIENT_PASSWORD`, then:
//!
//! ```console
//! $ cargo test -p evolution-jmap-mail-sync --test live_server_send -- --ignored
//! ```
//!
//! This crate has no `live-server` feature. `#[ignore]` keeps the test out of
//! a plain `cargo test`.
//!
//! The tests skip when `JMAP_LIVE_SERVER_WRITE_USER` or
//! `JMAP_LIVE_SERVER_RECIPIENT_USER` is unset. They panic when one of these
//! variables is set but its `_PASSWORD` variable or `JMAP_LIVE_SERVER_URL` is
//! unset.

use std::env;
use std::time::Duration;

use jmap_mail_sync::identity::Choice;
use jmap_mail_sync::{EarlierSend, Filing, FolderRole, MailSync, Outgoing, Refusals, SyncError};
use jmap_proto::mail::{Envelope, EnvelopeAddress};
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_test_support::{connect_for_write, connect_recipient, unique_suffix};

/// The sending identity for `sender_email`.
///
/// On Cyrus default-domain accounts, `Identity/get` returns an empty string for
/// `email`. No identity covers the address then, and this is the first one.
fn resolve_sender_identity(sync: &MailSync, sender_email: &str) -> jmap_proto::Id {
    sync.sender_for(sender_email, None)
        .expect("the write-test account needs an identity")
        .identity
}

/// Sends a message from the write-test account to the recipient account and
/// polls `MailSync::messages` of the recipient until the message arrives.
/// This shows delivery, not only an accepted submission. Then it checks the
/// Drafts and Sent mailboxes of the sender.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn sending_a_message_delivers_to_a_second_account_on_the_real_server() {
    let Some(sender_client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the send test");
        return;
    };
    let Some(recipient_client) = connect_recipient() else {
        eprintln!("JMAP_LIVE_SERVER_RECIPIENT_USER/_PASSWORD not set; skipping the send test");
        return;
    };

    let sender_email = env::var("JMAP_LIVE_SERVER_WRITE_USER").unwrap();
    let recipient_email = env::var("JMAP_LIVE_SERVER_RECIPIENT_USER").unwrap();

    let sender_account_id = sender_client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let sync = MailSync::new(sender_client, sender_account_id);

    let identity = resolve_sender_identity(&sync, &sender_email);
    let mailboxes = sync
        .outgoing_mailboxes()
        .expect("the write-test account needs somewhere to stage an outgoing message");
    let staging = mailboxes.staging.clone();
    let destination = mailboxes
        .destination
        .clone()
        .expect("the write-test account needs a Sent mailbox to prove the filing half of this");

    let sender_addr = if sender_email.contains('@') {
        sender_email.clone()
    } else {
        format!("{sender_email}@example.com")
    };
    let recipient_addr = if recipient_email.contains('@') {
        recipient_email.clone()
    } else {
        format!("{recipient_email}@example.com")
    };

    let subject = format!("agent-mailsync-send-{}", unique_suffix());
    let message = format!(
        "From: {sender_addr}\r\n\
         To: {recipient_addr}\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{subject}@agent-livewrite.net>\r\n\
         Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\
         \r\n\
         Sent via MailSync::send_message against a real server.\r\n"
    );

    let uid = sync
        .send_message(Outgoing {
            source: message.into_bytes(),
            identity,
            envelope: Some(Envelope::new(
                EnvelopeAddress::new(sender_addr.clone()),
                [EnvelopeAddress::new(recipient_addr.clone())],
            )),
            staging: mailboxes.staging,
            destination: mailboxes.destination,
        })
        .expect("MailSync::send_message failed against the real server");

    let recipient_account_id = recipient_client
        .primary_account(CAPABILITY_MAIL)
        .expect("the recipient account needs the mail capability");
    let recipient_sync = MailSync::new(recipient_client, recipient_account_id);
    let (_, tree) = recipient_sync
        .folder_tree()
        .expect("listing the recipient's folder tree failed");
    let inbox_id = tree
        .role(FolderRole::Inbox)
        .expect("the recipient account needs an Inbox")
        .id
        .clone();

    // Delivery can occur after `send_message` returns. Poll at most 20 times,
    // with 1 second between attempts.
    let mut delivered = None;
    for _ in 0..20 {
        let (_, messages) = recipient_sync
            .messages(&inbox_id)
            .expect("listing the recipient's Inbox failed");
        if let Some(row) = messages
            .into_iter()
            .find(|row| row.subject.as_deref() == Some(subject.as_str()))
        {
            delivered = Some(row);
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let delivered = delivered.unwrap_or_else(|| {
        panic!("the message sent via MailSync::send_message (uid {uid}) never showed up in the recipient's Inbox after 20s of polling")
    });

    assert_eq!(delivered.subject.as_deref(), Some(subject.as_str()));

    // The premise of `Outgoing::accepted_patch`: when the server accepts the
    // submission, it also applies the `$draft`, `$seen` and `mailboxIds`
    // patch.
    let (_, staging_messages) = sync
        .messages(&staging)
        .expect("listing the sender's own staging mailbox failed");
    assert!(
        staging_messages
            .iter()
            .all(|row| row.subject.as_deref() != Some(subject.as_str())),
        "the sent message (uid {uid}) is still left behind in the staging mailbox on the real server"
    );

    let (_, destination_messages) = sync
        .messages(&destination)
        .expect("listing the sender's own destination mailbox failed");
    let filed = destination_messages
        .into_iter()
        .find(|row| row.subject.as_deref() == Some(subject.as_str()))
        .unwrap_or_else(|| {
            panic!(
                "the sent message (uid {uid}) never showed up in the sender's own destination \
                 mailbox on the real server"
            )
        });
    assert!(
        !filed.flags.draft,
        "the sent message (uid {uid}) still carries $draft on the real server"
    );
    assert!(
        filed.flags.seen,
        "the sent message (uid {uid}) came back unread in the sender's own mailbox"
    );
}

/// Sends a message whose headers name only the sender. Only the envelope
/// names the recipient, as for a Bcc recipient.
///
/// `jmap-mail/src/envelope.rs` keeps the envelope apart from the headers for
/// this case. A server that delivers from the headers, not from
/// `envelope.rcptTo`, does not deliver to a Bcc recipient.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_envelope_recipient_absent_from_every_header_is_still_delivered() {
    let Some(sender_client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the send test");
        return;
    };
    let Some(recipient_client) = connect_recipient() else {
        eprintln!("JMAP_LIVE_SERVER_RECIPIENT_USER/_PASSWORD not set; skipping the send test");
        return;
    };

    let sender_email = env::var("JMAP_LIVE_SERVER_WRITE_USER").unwrap();
    let recipient_email = env::var("JMAP_LIVE_SERVER_RECIPIENT_USER").unwrap();

    let sender_account_id = sender_client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let sync = MailSync::new(sender_client, sender_account_id);

    let identity = resolve_sender_identity(&sync, &sender_email);
    let mailboxes = sync
        .outgoing_mailboxes()
        .expect("the write-test account needs somewhere to stage an outgoing message");

    let sender_addr = if sender_email.contains('@') {
        sender_email.clone()
    } else {
        format!("{sender_email}@example.com")
    };
    let recipient_addr = if recipient_email.contains('@') {
        recipient_email.clone()
    } else {
        format!("{recipient_email}@example.com")
    };

    let subject = format!("agent-mailsync-bcc-{}", unique_suffix());
    // `To` names the sender. The recipient address is not in the source
    // bytes, as for a real Bcc.
    let message = format!(
        "From: {sender_addr}\r\n\
         To: {sender_addr}\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{subject}@agent-livewrite.net>\r\n\
         Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\
         \r\n\
         Sent via MailSync::send_message's envelope, with no header naming the recipient.\r\n"
    );

    let uid = sync
        .send_message(Outgoing {
            source: message.into_bytes(),
            identity,
            envelope: Some(Envelope::new(
                EnvelopeAddress::new(sender_addr.clone()),
                [EnvelopeAddress::new(recipient_addr.clone())],
            )),
            staging: mailboxes.staging,
            destination: mailboxes.destination,
        })
        .expect("MailSync::send_message failed against the real server");

    let recipient_account_id = recipient_client
        .primary_account(CAPABILITY_MAIL)
        .expect("the recipient account needs the mail capability");
    let recipient_sync = MailSync::new(recipient_client, recipient_account_id);
    let (_, tree) = recipient_sync
        .folder_tree()
        .expect("listing the recipient's folder tree failed");
    let inbox_id = tree
        .role(FolderRole::Inbox)
        .expect("the recipient account needs an Inbox")
        .id
        .clone();

    // Delivery can occur after `send_message` returns. Poll at most 20 times,
    // with 1 second between attempts.
    let mut delivered = None;
    for _ in 0..20 {
        let (_, messages) = recipient_sync
            .messages(&inbox_id)
            .expect("listing the recipient's Inbox failed");
        if let Some(row) = messages
            .into_iter()
            .find(|row| row.subject.as_deref() == Some(subject.as_str()))
        {
            delivered = Some(row);
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let delivered = delivered.unwrap_or_else(|| {
        panic!(
            "the message sent via MailSync::send_message (uid {uid}) with an envelope-only \
             recipient never showed up in that recipient's Inbox after 20s of polling — the \
             real server appears to deliver from headers, not the envelope"
        )
    });

    assert_eq!(delivered.subject.as_deref(), Some(subject.as_str()));
    assert!(
        delivered
            .to
            .iter()
            .all(|to| to.email != recipient_addr && to.email != recipient_email),
        "the delivered message's own To header names the envelope-only recipient \
         ({recipient_addr}); it should name only the sender, the same way a real Bcc \
         recipient's address never appears in the headers"
    );
}

/// A send that stops after the import leaves a draft. The next try finds it by
/// its bytes, and after the submission it finds the sent message.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unfinished_send_is_found_again_on_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the send test");
        return;
    };
    let email = env::var("JMAP_LIVE_SERVER_WRITE_USER").unwrap();
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let sync = MailSync::new(client, account_id);
    let mailboxes = sync.outgoing_mailboxes().expect("mailboxes for a send");
    let address = match email.contains('@') {
        true => email.clone(),
        false => format!("{email}@example.com"),
    };
    let subject = format!("agent-send-again-{}", unique_suffix());
    let mut outgoing = Outgoing {
        source: format!(
            "From: {address}\r\nTo: {address}\r\nSubject: {subject}\r\n\
             Message-ID: <{subject}@agent-livewrite.net>\r\n\r\nThe text A.\r\n"
        )
        .into_bytes(),
        identity: resolve_sender_identity(&sync, &email),
        envelope: Some(Envelope::new(
            EnvelopeAddress::new(address.clone()),
            [EnvelopeAddress::new(address)],
        )),
        staging: mailboxes.staging,
        destination: mailboxes.destination,
    };
    let sent = outgoing.source.clone();
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");

    let found = sync.find_earlier_send(&outgoing).expect("found");
    assert_eq!(found, Some(EarlierSend::Staged(uid.clone())));
    let text = sent.len() - "A.\r\n".len();
    outgoing.source[text] = b'B';
    assert_eq!(sync.find_earlier_send(&outgoing).expect("found"), None);

    outgoing.source = sent;
    sync.submit_staged_message(&uid, &outgoing).expect("sent");
    let found = sync.find_earlier_send(&outgoing).expect("found");
    assert_eq!(
        found,
        Some(EarlierSend::Submitted(uid.clone(), Refusals::default()))
    );

    // A redirect can have the same `Message-ID` and size as the sent message.
    let sent = outgoing.source.clone();
    outgoing.source[text] = b'B';
    assert_eq!(sync.find_earlier_send(&outgoing).expect("found"), None);
    outgoing.source = sent;

    // The user deletes the sent message before the next try.
    let (_, tree) = sync.folder_tree().expect("the folders");
    let trash = tree.role(FolderRole::Trash).expect("a trash").id.clone();
    let sent_mailbox = outgoing.destination.clone().expect("a Sent mailbox");
    sync.file_message(&uid, &Filing::moved(sent_mailbox, trash.clone()))
        .expect("moved");
    let found = sync.find_earlier_send(&outgoing).expect("found");
    assert_eq!(
        found,
        Some(EarlierSend::Submitted(uid.clone(), Refusals::default()))
    );
    let filed = sync.file_submitted_message(&uid, &outgoing).expect("read");
    assert!(!filed, "the deleted message counts as the copy in Sent");
    sync.expunge_message(&uid, &trash).expect("removed");
}

/// The server sends the message and cannot move it, because the Sent mailbox is
/// gone. The send succeeds, and the message does not stay a draft.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_sent_message_that_the_real_server_cannot_file_is_not_a_draft() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the send test");
        return;
    };
    let email = env::var("JMAP_LIVE_SERVER_WRITE_USER").unwrap();
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let sync = MailSync::new(client, account_id);
    let mailboxes = sync.outgoing_mailboxes().expect("mailboxes for a send");
    let address = match email.contains('@') {
        true => email.clone(),
        false => format!("{email}@example.com"),
    };
    let subject = format!("agent-send-unfiled-{}", unique_suffix());
    let outgoing = Outgoing {
        source: format!(
            "From: {address}\r\nTo: {address}\r\nSubject: {subject}\r\n\
             Message-ID: <{subject}@agent-livewrite.net>\r\n\r\nHello.\r\n"
        )
        .into_bytes(),
        identity: resolve_sender_identity(&sync, &email),
        envelope: Some(Envelope::new(
            EnvelopeAddress::new(address.clone()),
            [EnvelopeAddress::new(address)],
        )),
        staging: mailboxes.staging.clone(),
        destination: Some("zzzzzz".into()),
    };
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");

    let filed = sync
        .submit_staged_message(&uid, &outgoing)
        .expect("sent")
        .filed;

    assert!(!filed, "no such mailbox");
    let (_, rows) = sync
        .messages(&mailboxes.staging)
        .expect("the mailbox lists");
    let row = rows.iter().find(|row| row.uid == uid).expect("the message");
    assert!(!row.flags.draft, "a sent message is marked as a draft");
    sync.expunge_message(&uid, &mailboxes.staging)
        .expect("the message to go away");
}

/// Stalwart creates a submission to an unknown mailbox and refuses it only in
/// the `deliveryStatus`. The message must stay a draft, and the next try must
/// not take the refused submission for a sent message.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_message_that_the_real_server_sends_to_nobody_stays_a_draft() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the send test");
        return;
    };
    let email = env::var("JMAP_LIVE_SERVER_WRITE_USER").unwrap();
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let sync = MailSync::new(client, account_id);
    let mailboxes = sync.outgoing_mailboxes().expect("mailboxes for a send");
    let address = match email.contains('@') {
        true => email.clone(),
        false => format!("{email}@example.com"),
    };
    let domain = address.rsplit('@').next().expect("a domain");
    let subject = format!("agent-send-refused-{}", unique_suffix());
    let nobody = format!("{subject}@{domain}");
    let outgoing = Outgoing {
        source: format!(
            "From: {address}\r\nTo: {nobody}\r\nSubject: {subject}\r\n\
             Message-ID: <{subject}@agent-livewrite.net>\r\n\r\nHello.\r\n"
        )
        .into_bytes(),
        identity: resolve_sender_identity(&sync, &email),
        envelope: Some(Envelope::new(
            EnvelopeAddress::new(address),
            [EnvelopeAddress::new(nobody.clone())],
        )),
        staging: mailboxes.staging.clone(),
        destination: mailboxes.destination,
    };
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");

    let result = sync.submit_staged_message(&uid, &outgoing);
    let next_try = sync.find_earlier_send(&outgoing);
    let (_, rows) = sync
        .messages(&mailboxes.staging)
        .expect("the mailbox lists");
    sync.expunge_message(&uid, &mailboxes.staging)
        .expect("the message to go away");

    match result {
        Err(SyncError::NobodyReached(refused)) => {
            assert!(refused.to_string().contains(&nobody), "{refused}");
        }
        other => panic!("nobody gets the message, but the send gave {other:?}"),
    }
    let row = rows.iter().find(|row| row.uid == uid).expect("the message");
    assert!(row.flags.draft, "an unsent message is not a draft");
    assert_eq!(next_try.expect("found"), Some(EarlierSend::Staged(uid)));
}

/// Sends from an address that no identity of the account covers, with and
/// without a chosen identity. Prints the answers of the server: RFC 8621 lets
/// the server accept or refuse each one.
///
/// `JMAP_LIVE_SERVER_UNLISTED_ADDRESS` is that address.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_address_without_an_identity_gets_the_answer_of_the_real_server() {
    let Ok(address) = env::var("JMAP_LIVE_SERVER_UNLISTED_ADDRESS") else {
        eprintln!("JMAP_LIVE_SERVER_UNLISTED_ADDRESS not set; skipping");
        return;
    };
    let client = connect_for_write().expect("the write-test account");
    let recipient = env::var("JMAP_LIVE_SERVER_RECIPIENT_USER").expect("a recipient");
    let account = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let sync = MailSync::new(client, account);
    let mailboxes = sync.outgoing_mailboxes().expect("somewhere to stage");
    let own = env::var("JMAP_LIVE_SERVER_WRITE_USER").unwrap();
    let choice = Choice {
        address: address.clone(),
        identity: own.clone(),
    };

    for choice in [None, Some(&choice)] {
        let sender = sync.sender_for(&address, choice).expect("an identity");
        assert!(!sender.matched, "an identity covers {address}");
        let expected = if choice.is_some() { &own } else { &address };
        assert_eq!(&sender.mail_from, expected);
        let subject = format!("agent-unlisted-{}", unique_suffix());
        let outgoing = Outgoing {
            source: format!(
                "From: {address}\r\nTo: {recipient}\r\nSubject: {subject}\r\n\
                 Message-ID: <{subject}@agent-livewrite.net>\r\n\
                 Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\r\nHello.\r\n"
            )
            .into_bytes(),
            identity: sender.identity,
            envelope: Some(Envelope::new(
                EnvelopeAddress::new(sender.mail_from.clone()),
                [EnvelopeAddress::new(recipient.clone())],
            )),
            staging: mailboxes.staging.clone(),
            destination: mailboxes.destination.clone(),
        };
        let uid = sync.stage_outgoing_message(&outgoing).expect("the import");
        let answer = sync.submit_staged_message(&uid, &outgoing);
        println!(
            "From {address}, mailFrom {}: {}",
            sender.mail_from,
            match &answer {
                Ok(_) => "accepted".to_owned(),
                Err(refusal) => refusal.to_string(),
            }
        );
        if answer.is_err() {
            sync.discard_staged_message(&uid).expect("the cleanup");
        }
    }
}
