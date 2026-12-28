// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The send of a message from the composer, against a mock server: the
//! `Email/import` into the account, the `EmailSubmission/set` to the server
//! submission system, and the message in the account after the send.
//!
//! Sending is the only write that goes out of the account. The tests check
//! these rules:
//!
//! - The server submits the same bytes that the composer made.
//! - The server uses the envelope from the caller. The real recipients are not
//!   always the header addresses.
//! - A sent message is no longer a draft, and it goes to the expected mailbox.

use jmap_mail_sync::{EarlierSend, Filing, MessageSummary, Outgoing, Refusals, SyncError};
use jmap_mock::{EmailSeed, MockServer, SubmissionUpdateFault};
use jmap_proto::Id;
use jmap_proto::mail::{DeliveryStatus, Envelope, EnvelopeAddress};

mod common;
use common::Fixture;

/// The RFC 5322 bytes that the Evolution composer gives to a transport.
const MESSAGE: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Subject: Lunch?\r\n\
Message-ID: <lunch@example.com>\r\n\
Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\
\r\n\
One o'clock at the usual place.\r\n";

/// The mock record of an accepted submission, copied out of the server lock.
struct Submission {
    email_id: Id,
    identity_id: Id,
    envelope: Envelope,
}

impl Fixture {
    /// The single submission that the server accepted, as recorded.
    fn only_submission(&self) -> Submission {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let outbox = &state.account(&self.account_id).unwrap().outbox;
        assert_eq!(outbox.len(), 1, "one accepted submission");
        let recorded = outbox.first().expect("the submission just counted");
        Submission {
            email_id: recorded.email_id.clone(),
            identity_id: recorded.identity_id.clone(),
            envelope: recorded.envelope.clone(),
        }
    }

    fn outbox_is_empty(&self) -> bool {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state.account(&self.account_id).unwrap().outbox.is_empty()
    }
}

/// The single row of a mailbox. Fails with the count if it is not one row.
fn only(messages: Vec<MessageSummary>) -> MessageSummary {
    assert_eq!(messages.len(), 1, "one message");
    messages.into_iter().next().expect("the row just counted")
}

/// The envelope that a transport makes from the Camel `from` and `recipients`.
fn envelope(from: &str, rcpt_to: &[&str]) -> Envelope {
    Envelope::new(
        EnvelopeAddress::new(from),
        rcpt_to.iter().map(|address| EnvelopeAddress::new(*address)),
    )
}

#[test]
fn a_sent_message_is_submitted_through_the_identity_it_names() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");

    let uid = fixture
        .sync()
        .send_message(Outgoing {
            source: MESSAGE.to_vec(),
            identity: identity.clone(),
            envelope: Some(envelope("alice@example.com", &["bob@example.com"])),
            staging: drafts,
            destination: Some(sent),
        })
        .expect("the message is sent");

    // The submission for the server MTA: this message, through this identity.
    // If the message gets to the account but not to submission, the user
    // thinks that it went out.
    let submission = fixture.only_submission();
    assert_eq!(submission.email_id, uid);
    assert_eq!(submission.identity_id, identity);
}

#[test]
fn the_bytes_the_composer_produced_are_the_bytes_the_account_holds() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();

    let uid = sync
        .send_message(Outgoing {
            source: MESSAGE.to_vec(),
            identity,
            envelope: None,
            staging: drafts,
            destination: Some(sent),
        })
        .expect("the message is sent");

    // This is why a send imports bytes and does not compose an `Email` from
    // properties. A rebuilt message has different bytes, and its signature
    // fails for the recipient *and* for the copy of the sender.
    let source = sync.message_source(&uid).expect("the message is readable");
    assert_eq!(source, MESSAGE);
}

#[test]
fn the_envelope_the_caller_names_is_the_envelope_that_goes_out() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");

    // The headers do not contain these addresses. This is a usual case: a `Bcc`
    // recipient has no header, a redirected message keeps its old headers, and
    // the envelope sender is often not the `From` address. An envelope from
    // the headers sends to Bob, not to the real recipients.
    fixture
        .sync()
        .send_message(Outgoing {
            source: MESSAGE.to_vec(),
            identity,
            envelope: Some(envelope(
                "alice@lists.example.com",
                &["carol@example.net", "dave@example.org"],
            )),
            staging: drafts,
            destination: Some(sent),
        })
        .expect("the message is sent");

    let submission = fixture.only_submission();
    assert_eq!(
        submission.envelope.mail_from.email,
        "alice@lists.example.com"
    );
    let rcpt_to: Vec<&str> = submission
        .envelope
        .rcpt_to
        .iter()
        .map(|address| address.email.as_str())
        .collect();
    assert_eq!(rcpt_to, ["carol@example.net", "dave@example.org"]);
}

#[test]
fn a_sent_message_leaves_the_mailbox_it_was_staged_in_for_the_one_it_is_filed_in() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");

    let uid = fixture
        .sync()
        .send_message(Outgoing {
            source: MESSAGE.to_vec(),
            identity,
            envelope: Some(envelope("alice@example.com", &["bob@example.com"])),
            staging: drafts.clone(),
            destination: Some(sent.clone()),
        })
        .expect("the message is sent");

    // The message is in the staging mailbox during the send. If it stays there,
    // the user finds it in Drafts after the send, as if not yet sent.
    assert!(fixture.listing(&drafts).is_empty(), "left behind in Drafts");

    let row = only(fixture.listing(&sent));
    assert_eq!(row.uid, uid);
    // It is not a draft and not unread, because the user wrote it.
    assert!(!row.flags.draft, "still a draft after being sent");
    assert!(row.flags.seen, "the sender's own message came back unread");
}

#[test]
fn a_message_with_nowhere_to_be_filed_stays_where_it_was_staged_and_is_no_longer_a_draft() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");

    let uid = fixture
        .sync()
        .send_message(Outgoing {
            source: MESSAGE.to_vec(),
            identity,
            envelope: Some(envelope("alice@example.com", &["bob@example.com"])),
            staging: drafts.clone(),
            destination: None,
        })
        .expect("the message is sent");

    // The caller gave no mailbox for the sent copy: the account has no Sent
    // role, or Evolution saves the copy itself. The message stays in the
    // staging mailbox, because RFC 8621 §4.6 requires at least one mailbox.
    // But it is no longer a draft, because it was sent.
    let row = only(fixture.listing(&drafts));
    assert_eq!(row.uid, uid);
    assert!(!row.flags.draft, "still a draft after being sent");
    assert!(row.flags.seen, "the sender's own message came back unread");
}

#[test]
fn an_identity_the_account_does_not_have_sends_nothing() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));

    let error = fixture
        .sync()
        .send_message(Outgoing {
            source: MESSAGE.to_vec(),
            identity: Id::new("I404"),
            envelope: Some(envelope("alice@example.com", &["bob@example.com"])),
            staging: drafts.clone(),
            destination: Some(sent.clone()),
        })
        .expect_err("a message submitted through no identity is not sent");

    // Keep the server refusal unchanged. The caller makes a message for the
    // user from it. A missing identity does not mean a broken account.
    match error {
        SyncError::Client(jmap_client::Error::Set(_)) => {}
        other => panic!("expected the server's refusal, got {other:?}"),
    }
    assert!(fixture.outbox_is_empty(), "a refused submission went out");

    // The draft stays in the staging mailbox, and it is still a draft. This is
    // correct for a refusal after the import: the work of the user is not
    // lost, and it is where the user looks for an unsent message.
    let row = only(fixture.listing(&drafts));
    assert!(row.flags.draft, "the unsent message is not marked a draft");
    // But it is read: the user wrote it, and an unread draft adds a bold line
    // and a count to Drafts. Here only the import sets `$seen`, because the
    // client does not apply the later patch.
    assert!(row.flags.seen, "the refused message came back unread");
    assert!(fixture.listing(&sent).is_empty(), "filed as though it went");
}

#[test]
fn a_message_over_the_accounts_upload_limit_is_not_sent() {
    let fixture = Fixture::started_with(MockServer::builder().size_upload(1024));
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");

    let error = fixture
        .sync()
        .send_message(Outgoing {
            source: vec![b'x'; 4096],
            identity,
            envelope: Some(envelope("alice@example.com", &["bob@example.com"])),
            staging: drafts.clone(),
            destination: None,
        })
        .expect_err("a message over the account's limit was sent");

    // Refused before the upload, with both numbers, as for an append. A send
    // uses the same import, and the session document gives the limit, so no
    // upload is necessary to find it.
    match error {
        SyncError::Client(jmap_client::Error::TooLarge { size, limit }) => {
            assert_eq!(size, 4096);
            assert_eq!(limit, 1024);
        }
        other => panic!("expected the upload limit, got {other:?}"),
    }
    assert!(fixture.outbox_is_empty(), "a refused submission went out");
    assert!(fixture.listing(&drafts).is_empty());
}

/// `find_earlier_send` is the retry guard for a send the account already
/// made: a queued send must not go out a second time only because Camel
/// never saw the first answer.
#[test]
fn find_earlier_send_finds_the_copy_a_previous_submission_sent() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();
    let outgoing = Outgoing {
        source: MESSAGE.to_vec(),
        identity,
        envelope: Some(envelope("alice@example.com", &["bob@example.com"])),
        staging: drafts,
        destination: Some(sent),
    };

    let uid = sync
        .send_message(outgoing.clone())
        .expect("the message is sent");

    assert_eq!(
        sync.find_earlier_send(&outgoing).unwrap(),
        Some(EarlierSend::Submitted(uid, Refusals::default())),
        "the just-submitted copy is an earlier send of the same outgoing message"
    );
}

/// An outgoing [`MESSAGE`] from Drafts to `destination`.
fn outgoing(identity: Id, drafts: &Id, destination: &Id) -> Outgoing {
    Outgoing {
        source: MESSAGE.to_vec(),
        identity,
        envelope: Some(envelope("alice@example.com", &["bob@example.com"])),
        staging: drafts.clone(),
        destination: Some(destination.clone()),
    }
}

#[test]
fn a_sent_message_that_the_server_did_not_file_is_filed_by_a_second_request() {
    for fault in [
        SubmissionUpdateFault::NotUpdated("serverFail".to_owned()),
        SubmissionUpdateFault::Method("serverFail".to_owned()),
    ] {
        let fixture = Fixture::start();
        let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
        let sent = fixture.seed_mailbox("Sent", Some("sent"));
        let identity = fixture.seed_identity("Alice", "alice@example.com");
        let sync = fixture.sync();
        let outgoing = outgoing(identity, &drafts, &sent);
        let uid = sync.stage_outgoing_message(&outgoing).expect("staged");
        let state = fixture.server.state();
        state.lock().unwrap().fail_next_submission_update = Some(fault);

        let filed = sync
            .submit_staged_message(&uid, &outgoing)
            .expect("the message went out")
            .filed;

        assert!(filed);
        assert_eq!(fixture.only_submission().email_id, uid);
        assert!(sync.messages(&drafts).expect("lists").1.is_empty());
        let row = only(sync.messages(&sent).expect("lists").1);
        assert!(!row.flags.draft, "a sent message is marked as a draft");
    }
}

#[test]
fn a_sent_message_with_no_place_to_go_is_not_a_draft() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();
    // Another client deleted the Sent mailbox after the lookup of its id.
    let outgoing = outgoing(identity, &drafts, &Id::new("gone"));
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");

    let filed = sync
        .submit_staged_message(&uid, &outgoing)
        .expect("the message went out")
        .filed;

    assert!(!filed, "the message is not in the Sent mailbox");
    let row = only(sync.messages(&drafts).expect("lists").1);
    assert!(!row.flags.draft, "a sent message is marked as a draft");
}

#[test]
fn a_message_that_waits_in_its_last_mailbox_is_filed_there_after_a_refusal() {
    let fixture = Fixture::start();
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();
    let outgoing = Outgoing {
        destination: None,
        ..outgoing(identity, &sent, &sent)
    };
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        state.fail_next_submission_update =
            Some(SubmissionUpdateFault::NotUpdated("serverFail".to_owned()));
        state
            .fail_next_method_with_status
            .push_back(("Email/set".to_owned(), 500));
    }

    let filed = sync
        .submit_staged_message(&uid, &outgoing)
        .expect("the message went out")
        .filed;

    assert!(filed, "the message is in Sent");
}

/// Lets the implicit update and the next `requests` requests for it fail.
fn refuse_the_filing(fixture: &Fixture, requests: usize) {
    let state = fixture.server.state();
    let mut state = state.lock().unwrap();
    state.fail_next_submission_update =
        Some(SubmissionUpdateFault::NotUpdated("serverFail".to_owned()));
    for _ in 0..requests {
        state
            .fail_next_method_with_status
            .push_back(("Email/set".to_owned(), 500));
    }
}

#[test]
fn the_next_try_files_a_sent_message_that_is_no_draft_any_more() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();
    let outgoing = outgoing(identity, &drafts, &sent);
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");
    refuse_the_filing(&fixture, 1);
    assert!(
        !sync
            .submit_staged_message(&uid, &outgoing)
            .expect("sent")
            .filed
    );

    assert!(sync.file_submitted_message(&uid, &outgoing).expect("read"));

    assert!(sync.messages(&drafts).expect("lists").1.is_empty());
    assert_eq!(only(sync.messages(&sent).expect("lists").1).uid, uid);
}

#[test]
fn the_next_try_removes_the_draft_mark_of_a_message_that_was_staged_in_sent() {
    let fixture = Fixture::start();
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();
    let outgoing = Outgoing {
        destination: None,
        ..outgoing(identity, &sent, &sent)
    };
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");
    refuse_the_filing(&fixture, 2);
    sync.submit_staged_message(&uid, &outgoing).expect("sent");
    let row = only(sync.messages(&sent).expect("lists").1);
    assert!(row.flags.draft, "the test did not leave a draft");

    refuse_the_filing(&fixture, 2);
    let filed = sync.file_submitted_message(&uid, &outgoing).expect("read");
    assert!(filed, "the message is in Sent, also with a draft mark");
    assert!(sync.file_submitted_message(&uid, &outgoing).expect("read"));

    let row = only(sync.messages(&sent).expect("lists").1);
    assert!(!row.flags.draft, "a sent message is marked as a draft");
}

/// The user can move a sent message before the next try, also when Sent is the
/// staging mailbox. That try must not say that Sent has the message.
#[test]
fn a_moved_message_that_was_staged_in_sent_is_not_in_sent() {
    let fixture = Fixture::start();
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let archive = fixture.seed_mailbox("Archive", Some("archive"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();
    let outgoing = Outgoing {
        destination: None,
        ..outgoing(identity, &sent, &sent)
    };
    let uid = sync.stage_outgoing_message(&outgoing).expect("staged");
    sync.submit_staged_message(&uid, &outgoing).expect("sent");
    sync.file_message(&uid, &Filing::moved(sent, archive))
        .expect("moved");

    assert!(!sync.file_submitted_message(&uid, &outgoing).expect("read"));
}

/// The search reads only the newest emails of this size.
#[test]
fn many_older_emails_of_the_same_size_do_not_hide_an_earlier_send() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |account| {
            for _ in 0..120 {
                let from = ("Bob", "bob@example.com");
                let mut seed = EmailSeed::new(sent.clone(), from, "x", "x", "2020-01-01T00:00:00Z");
                seed.raw_source = Some(vec![b'x'; MESSAGE.len()]);
                account.seed_email(seed);
            }
        });
    let sync = fixture.sync();
    let outgoing = outgoing(identity, &drafts, &sent);
    let uid = sync.send_message(outgoing.clone()).expect("sent");

    let found = sync.find_earlier_send(&outgoing).expect("found");

    assert_eq!(
        found,
        Some(EarlierSend::Submitted(uid, Refusals::default()))
    );
}

/// The server leaves out the envelope, and its status does not name each recipient. Somebody
/// can have the message, so it must not go out again.
#[test]
fn an_earlier_send_with_a_status_for_only_some_recipients_counts_as_sent() {
    let fixture = Fixture::start();
    let drafts = fixture.seed_mailbox("Drafts", Some("drafts"));
    let sent = fixture.seed_mailbox("Sent", Some("sent"));
    let identity = fixture.seed_identity("Alice", "alice@example.com");
    let sync = fixture.sync();
    let recipients = ["bob@example.com", "carol@example.com"];
    let outgoing = Outgoing {
        envelope: Some(envelope("alice@example.com", &recipients)),
        ..outgoing(identity, &drafts, &sent)
    };
    let uid = sync.send_message(outgoing.clone()).expect("sent");
    fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |account| {
            let mut submissions = account.submissions.iter();
            let (id, submission) = submissions.next().expect("one submission");
            let (id, mut submission) = (id.clone(), submission.clone());
            drop(submissions);
            submission.envelope = None;
            let refused = DeliveryStatus::new("550 5.1.1 No mailbox").with_delivered("no");
            submission.delivery_status = Some([("bob@example.com".to_owned(), refused)].into());
            account
                .submissions
                .transaction(|txn| txn.update(&id, submission));
        });

    let found = sync.find_earlier_send(&outgoing).expect("found");

    let Some(EarlierSend::Submitted(found, refused)) = found else {
        panic!("the message would go out again: {found:?}");
    };
    assert_eq!(found, uid);
    assert_eq!(refused.to_string(), "bob@example.com: 550 5.1.1 No mailbox");
}
