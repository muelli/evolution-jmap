// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A send whose `EmailSubmission/set` answer is lost must not go out twice.
//!
//! The server can send the message and then lose the answer, for example
//! when the connection drops. `send_to_sync` then fails, and Evolution keeps
//! the message in the Outbox and sends it again later. The second send must
//! find the first submission and not submit the message again.

use jmap_client::{Client, Credentials};
use jmap_mail::transport::JmapTransport;
use jmap_mail_sync::{MailSync, Outgoing};
use jmap_mock::{MockServer, SubmissionUpdateFault};
use jmap_proto::Id;
use jmap_proto::mail::{Envelope, EnvelopeAddress, role};

const MESSAGE: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Message-ID: <lunch-1@example.com>\r\n\
Subject: Lunch?\r\n\
\r\n\
One o'clock at the usual place.\r\n";

/// A second message of the same size, with a different `Message-ID`.
const OTHER: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Message-ID: <lunch-2@example.com>\r\n\
Subject: Lunch?\r\n\
\r\n\
One o'clock at the usual place.\r\n";

fn envelope() -> Envelope {
    Envelope::new(
        EnvelopeAddress::new("alice@example.com"),
        [EnvelopeAddress::new("bob@example.com")],
    )
}

struct Setup {
    server: MockServer,
    account_id: Id,
    drafts: Id,
    sent: Id,
    identity: Id,
}

fn setup() -> Setup {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    let (drafts, sent, identity) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        (
            account.seed_mailbox("Drafts", Some(role::DRAFTS)),
            account.seed_mailbox("Sent", Some(role::SENT)),
            account.seed_identity("Alice", "alice@example.com"),
        )
    };
    Setup {
        server,
        account_id,
        drafts,
        sent,
        identity,
    }
}

impl Setup {
    fn sync(&self) -> MailSync {
        let client = Client::connect(self.server.origin(), Credentials::none()).expect("connected");
        MailSync::new(client, self.account_id.clone())
    }

    /// The first send: the server runs the submission, and the answer is lost.
    fn send_and_lose_the_answer(&self, source: &[u8]) {
        let sync = self.sync();
        let outgoing = Outgoing {
            source: source.to_vec(),
            identity: self.identity.clone(),
            envelope: Some(envelope()),
            staging: self.drafts.clone(),
            destination: Some(self.sent.clone()),
        };
        let uid = sync
            .stage_outgoing_message(&outgoing)
            .expect("the message stages");
        self.server.drop_next_websocket_after_dispatch();
        assert!(
            sync.submit_staged_message(&uid, &outgoing).is_err(),
            "the answer of the submission was not lost"
        );
    }

    fn submissions(&self) -> usize {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&self.account_id)
            .unwrap()
            .submissions
            .iter()
            .count()
    }

    fn imports(&self) -> usize {
        self.server
            .method_calls()
            .iter()
            .filter(|call| call.as_str() == "Email/import")
            .count()
    }
}

#[test]
fn a_send_whose_submission_answer_is_lost_goes_out_once() {
    let setup = setup();
    setup.send_and_lose_the_answer(MESSAGE);
    assert_eq!(
        setup.submissions(),
        1,
        "the server did not run the first submission"
    );

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    let sent = transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the second send failed: {error:?}"));

    assert_eq!(setup.submissions(), 1, "the message went out two times");
    assert_eq!(
        setup.imports(),
        1,
        "the second send imported the message again"
    );
    let (_, in_sent) = setup.sync().messages(&setup.sent).expect("Sent lists");
    assert_eq!(in_sent.len(), 1, "Sent has a wrong count of copies");
    assert_eq!(
        in_sent[0].uid, sent.uid,
        "the send names a different message"
    );
    assert!(sent.saved, "Evolution would save a second copy");
}

#[test]
fn a_different_message_of_the_same_size_still_goes_out() {
    let setup = setup();
    setup.send_and_lose_the_answer(MESSAGE);

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    transport
        .send_message(OTHER.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the send failed: {error:?}"));

    assert_eq!(setup.submissions(), 2, "the other message did not go out");
}

#[test]
fn a_canceled_earlier_submission_does_not_count_as_sent() {
    let setup = setup();
    setup.send_and_lose_the_answer(MESSAGE);
    {
        let state = setup.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&setup.account_id).unwrap();
        let ids: Vec<Id> = account
            .submissions
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            account.submissions.get_mut(&id).unwrap().undo_status = Some("canceled".to_owned());
        }
    }

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the second send failed: {error:?}"));

    assert_eq!(setup.submissions(), 2, "the message did not go out again");
}

/// The server stops after it sent the message and before it filed the message.
#[test]
fn a_sent_message_that_was_not_filed_is_filed_by_the_next_try() {
    let setup = setup();
    setup
        .server
        .state()
        .lock()
        .unwrap()
        .fail_next_submission_update =
        Some(SubmissionUpdateFault::NotUpdated("serverFail".to_owned()));
    setup.send_and_lose_the_answer(MESSAGE);

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    let sent = transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the second send failed: {error:?}"));

    assert_eq!(setup.submissions(), 1, "the message went out two times");
    assert!(sent.saved, "Evolution would save a second copy");
    let (_, in_drafts) = setup.sync().messages(&setup.drafts).expect("Drafts lists");
    assert!(in_drafts.is_empty(), "the sent message is still in Drafts");
    let (_, in_sent) = setup.sync().messages(&setup.sent).expect("Sent lists");
    assert_eq!(in_sent.len(), 1, "Sent has a wrong count of copies");
    assert!(!in_sent[0].flags.draft, "the sent message is still a draft");
}

#[test]
fn a_sent_message_that_the_server_still_does_not_file_leaves_the_copy_to_evolution() {
    let setup = setup();
    setup
        .server
        .state()
        .lock()
        .unwrap()
        .fail_next_submission_update =
        Some(SubmissionUpdateFault::NotUpdated("serverFail".to_owned()));
    setup.send_and_lose_the_answer(MESSAGE);
    setup
        .server
        .state()
        .lock()
        .unwrap()
        .fail_next_method_with_status
        .push_back(("Email/set".to_owned(), 500));

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    let sent = transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the second send failed: {error:?}"));

    assert_eq!(setup.submissions(), 1, "the message went out two times");
    assert!(!sent.saved, "Evolution was told that Sent has the copy");
    let (_, in_drafts) = setup.sync().messages(&setup.drafts).expect("Drafts lists");
    assert_eq!(in_drafts.len(), 1);
    assert!(
        !in_drafts[0].flags.draft,
        "the sent message is still a draft"
    );
}

/// Moves the only message of Sent, or of Drafts, to a new mailbox.
fn move_away(setup: &Setup, from: &Id, name: &str, mailbox_role: &str) -> Id {
    let target = setup
        .server
        .with_account_mut(setup.account_id.clone(), |account| {
            account.seed_mailbox(name, Some(mailbox_role))
        });
    let (_, listed) = setup.sync().messages(from).expect("the mailbox lists");
    let client = Client::connect(setup.server.origin(), Credentials::none()).expect("connected");
    let mailboxes = serde_json::json!({ "mailboxIds": { target.as_str(): true } });
    client
        .email_update(&setup.account_id, &listed[0].uid, mailboxes)
        .expect("the message moves");
    target
}

/// The Outbox still has the message. The user archives the copy in Sent before
/// the next try.
#[test]
fn a_sent_message_that_the_user_archived_does_not_go_out_again() {
    let setup = setup();
    setup.send_and_lose_the_answer(MESSAGE);
    let archive = move_away(&setup, &setup.sent, "Archive", role::ARCHIVE);

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    let sent = transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the second send failed: {error:?}"));

    assert_eq!(setup.submissions(), 1, "the message went out two times");
    assert!(
        !sent.saved,
        "no copy is in Sent, so Evolution must save one"
    );
    let (_, archived) = setup.sync().messages(&archive).expect("Archive lists");
    assert_eq!(archived.len(), 1, "the send moved the archived message");
}

/// The server sent the message and did not file it. The user deletes the
/// draft, because the send failed.
#[test]
fn a_sent_message_whose_draft_the_user_deleted_does_not_go_out_again() {
    let setup = setup();
    setup
        .server
        .state()
        .lock()
        .unwrap()
        .fail_next_submission_update =
        Some(SubmissionUpdateFault::NotUpdated("serverFail".to_owned()));
    setup.send_and_lose_the_answer(MESSAGE);
    let trash = move_away(&setup, &setup.drafts, "Trash", role::TRASH);

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    let sent = transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the second send failed: {error:?}"));

    assert_eq!(setup.submissions(), 1, "the message went out two times");
    assert!(
        !sent.saved,
        "no copy is in Sent, so Evolution must save one"
    );
    let (_, deleted) = setup.sync().messages(&trash).expect("Trash lists");
    assert_eq!(deleted.len(), 1, "the send took the message out of Trash");
}

/// A draft with the same bytes in another folder was not sent, so it stops no send.
#[test]
fn an_unsent_copy_in_another_folder_does_not_stop_the_send() {
    let setup = setup();
    let outgoing = Outgoing {
        source: MESSAGE.to_vec(),
        identity: setup.identity.clone(),
        envelope: Some(envelope()),
        staging: setup.drafts.clone(),
        destination: Some(setup.sent.clone()),
    };
    setup
        .sync()
        .stage_outgoing_message(&outgoing)
        .expect("staged");
    move_away(&setup, &setup.drafts, "Archive", role::ARCHIVE);

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    let sent = transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the send failed: {error:?}"));

    assert_eq!(setup.submissions(), 1, "the message did not go out");
    assert_eq!(setup.imports(), 2);
    assert!(sent.saved);
}

/// Evolution keeps the `Message-ID` when the user redirects a message. Two
/// redirects then have the same size when the addresses have the same length.
#[test]
fn a_redirect_to_a_second_address_of_the_same_length_goes_out() {
    let setup = setup();
    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    for recipient in ["ann@example.com", "tom@example.com"] {
        let resent = format!("Resent-From: alice@example.com\r\nResent-To: {recipient}\r\n");
        let source = [resent.as_bytes(), MESSAGE].concat();
        let envelope = Envelope::new(
            EnvelopeAddress::new("alice@example.com"),
            [EnvelopeAddress::new(recipient)],
        );
        transport
            .send_message(source, envelope, None)
            .unwrap_or_else(|error| panic!("the redirect failed: {error:?}"));
    }

    assert_eq!(setup.submissions(), 2, "the second redirect did not go out");
}

/// Only the bytes show if the message went out. With no bytes, the message
/// stays in the Outbox: it is not lost and does not go out two times.
#[test]
fn a_sent_message_that_does_not_read_fails_the_next_try() {
    let setup = setup();
    setup.send_and_lose_the_answer(MESSAGE);
    let blobs = setup
        .server
        .with_account_mut(setup.account_id.clone(), |account| {
            std::mem::take(&mut account.blobs)
        });

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    let sent = transport.send_message(MESSAGE.to_vec(), envelope(), None);
    assert!(sent.is_err(), "the message is reported as sent");
    assert_eq!(setup.submissions(), 1, "the message went out two times");

    setup
        .server
        .with_account_mut(setup.account_id.clone(), |account| account.blobs = blobs);
    transport
        .send_message(MESSAGE.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the third send failed: {error:?}"));
    assert_eq!(setup.submissions(), 1, "the message went out two times");
}

/// A message from the composer has other bytes when Evolution sends it again
/// from the Outbox. Camel moves `User-Agent` to the end and folds a long header
/// at a different space. The size stays the same.
#[test]
fn a_retry_from_the_outbox_with_the_headers_in_another_order_goes_out_once() {
    let first = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>, \"Bob, the Builder\"\r\n <builder@example.com>\r\n\
Message-ID: <lunch-3@example.com>\r\n\
User-Agent: Evolution 3.56.2\r\n\
MIME-Version: 1.0\r\n\
\r\n\
One o'clock at the usual place.\r\n";
    let again = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>, \"Bob, the\r\n Builder\" <builder@example.com>\r\n\
Message-ID: <lunch-3@example.com>\r\n\
MIME-Version: 1.0\r\n\
User-Agent: Evolution 3.56.2\r\n\
\r\n\
One o'clock at the usual place.\r\n";
    assert_eq!(first.len(), again.len());
    let setup = setup();
    setup.send_and_lose_the_answer(first);

    let transport = JmapTransport::detached();
    transport.install_connection(setup.sync());
    transport
        .send_message(again.to_vec(), envelope(), None)
        .unwrap_or_else(|error| panic!("the second send failed: {error:?}"));

    assert_eq!(setup.submissions(), 1, "the message went out two times");
}
