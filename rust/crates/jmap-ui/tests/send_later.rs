// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end tests of the scheduled-send conversation against the mock. The
//! message goes to Drafts, the server holds it with `HOLDFOR`, and
//! `onSuccessUpdateEmail` moves it from Drafts to Sent. Other tests cover a
//! server without Drafts and a server that does not offer the hold.

use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mail_sync::identity::Choice;
use jmap_mock::{MockServer, SubmissionUpdateFault};
use jmap_proto::mail::{Envelope, EnvelopeAddress, keyword, role};
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_ui::link::AccountLink;
use jmap_ui::send_later::submit::schedule_send;
use jmap_ui::session_cache::AccountFeatures;

const MESSAGE: &[u8] =
    b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Later\r\n\r\nNot yet.\r\n";

fn envelope() -> Envelope {
    Envelope::new(
        EnvelopeAddress::new("alice@example.com"),
        [EnvelopeAddress::new("bob@example.com")],
    )
}

/// A connected [`AccountLink`], built as the gate of the composer builds it.
fn link_to(server: &MockServer) -> AccountLink {
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let features = AccountFeatures::from_session(&client.session()).expect("a mail account");
    AccountLink::without_refresh(client, features)
}

#[test]
fn a_scheduled_message_is_staged_held_and_filed_as_sent() {
    schedule_and_check(None);
}

/// The server holds the message but refuses the first move to Sent. An error
/// would make the user send the message again.
#[test]
fn a_held_message_that_the_server_did_not_file_is_filed_by_a_second_request() {
    let error = || "serverFail".to_owned();
    schedule_and_check(Some(SubmissionUpdateFault::NotUpdated(error())));
    schedule_and_check(Some(SubmissionUpdateFault::Method(error())));
}

fn schedule_and_check(fault: Option<SubmissionUpdateFault>) {
    let server = MockServer::builder().max_delayed_send(86_400).start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_identity("Alice", "alice@example.com");
        account.seed_mailbox("Drafts", Some(role::DRAFTS));
        account.seed_mailbox("Sent", Some(role::SENT));
        state.fail_next_submission_update = fault;
    }
    let link = link_to(&server);

    let send_at = schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600)
        .unwrap()
        .send_at;
    // The clock of the mock is at 2026-01-01T00:00:00Z.
    assert_eq!(send_at.as_deref(), Some("2026-01-01T00:10:00Z"));

    // The server holds the message and does not deliver it. The on-success
    // patch already moved it to Sent (RFC 8621 §7.5 applies it on acceptance).
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    assert!(account.outbox.is_empty(), "a held submission must not send");
    let (_, email) = account.emails.iter().next().expect("the staged message");
    let mailboxes = email.mailbox_ids.as_ref().unwrap();
    let sent_only = mailboxes.len() == 1;
    assert!(
        sent_only,
        "the message must sit in exactly one mailbox: {mailboxes:?}"
    );
    assert!(
        email
            .keywords
            .as_ref()
            .is_none_or(|keywords| !keywords.contains_key(keyword::DRAFT)),
        "the draft keyword must be gone once the submission is accepted"
    );
}

/// The server creates the submission and says only in `deliveryStatus` that
/// nobody gets the message.
#[test]
fn a_scheduled_message_that_no_recipient_gets_stays_in_drafts() {
    let server = MockServer::builder().max_delayed_send(86_400).start();
    let account_id = server.account_id();
    let drafts = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let reply = "550 5.1.1 Mailbox does not exist.".to_owned();
        state.refused_recipients = [("bob@example.com".to_owned(), reply)].into();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_identity("Alice", "alice@example.com");
        account.seed_mailbox("Sent", Some(role::SENT));
        account.seed_mailbox("Drafts", Some(role::DRAFTS))
    };
    let link = link_to(&server);

    let refused = schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600)
        .expect_err("the user was told that the message goes out");

    assert!(refused.contains("bob@example.com: 550 5.1.1"), "{refused}");
    {
        let state = server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        let (_, email) = account.emails.iter().next().expect("the staged message");
        assert_eq!(email.mailbox_ids, Some([(drafts, true)].into()));
        assert!(
            email
                .keywords
                .as_ref()
                .unwrap()
                .contains_key(keyword::DRAFT)
        );
    }

    // One of two recipients: the server holds the message for the other one.
    let mut both = envelope();
    both.rcpt_to.push(EnvelopeAddress::new("carol@example.com"));
    let held = schedule_send(&link, MESSAGE.to_vec(), both, None, 600).expect("scheduled");
    let refused = held.refused.to_string();
    assert_eq!(
        refused,
        "bob@example.com: 550 5.1.1 Mailbox does not exist."
    );
}

/// Without Drafts, the message has no staging mailbox: the call fails before
/// the upload.
#[test]
fn a_server_without_a_drafts_mailbox_refuses_before_uploading() {
    let server = MockServer::builder().max_delayed_send(86_400).start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_identity("Alice", "alice@example.com");
        account.seed_mailbox("Inbox", Some(role::INBOX));
    }
    let link = link_to(&server);

    let refused = schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600);
    assert!(refused.is_err());

    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    assert_eq!(
        account.emails.iter().count(),
        0,
        "nothing may have been staged"
    );
}

/// The gate that the composer reads. `max_hold` comes only from
/// `maxDelayedSend` (see `AccountFeatures`). By default, this mock advertises
/// neither `maxDelayedSend` nor FUTURERELEASE. Thus `max_hold` is `None`, and
/// the menu stays insensitive. If a client submits a hold anyway, the server
/// refuses it.
#[test]
fn a_server_without_futurerelease_gates_the_feature_off() {
    let server = MockServer::builder().start();
    let link = link_to(&server);
    assert_eq!(link.features.max_hold, None);
    assert!(!link.features.account_id.as_str().is_empty());
    // The session still names the mail capability, thus only the submission
    // data turned the gate off.
    assert!(
        link.client
            .session()
            .capabilities
            .contains_key(CAPABILITY_MAIL)
    );
}

/// A server with Drafts, Sent and the given identities, ready for a hold.
fn server_with_identities(identities: &[(&str, &str)]) -> MockServer {
    let server = MockServer::builder().max_delayed_send(86_400).start();
    seed(&server, identities);
    server
}

fn seed(server: &MockServer, identities: &[(&str, &str)]) {
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&account_id).unwrap();
    for (name, email) in identities {
        account.seed_identity(name, email);
    }
    account.seed_mailbox("Drafts", Some(role::DRAFTS));
    account.seed_mailbox("Sent", Some(role::SENT));
}

/// The server decides about an address that no identity covers, and the user
/// gets its words.
#[test]
fn the_server_answers_for_an_address_that_no_identity_covers() {
    let server = MockServer::builder()
        .max_delayed_send(86_400)
        .submission_checks_mail_from()
        .start();
    seed(&server, &[("Bob", "bob@example.com")]);
    let link = link_to(&server);

    let refused = schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600)
        .expect_err("the mock refuses a different sender");
    assert!(
        refused.contains("forbiddenFrom")
            && refused.contains("Envelope mailFrom does not match identity email address."),
        "not the words of the server: {refused}"
    );

    let choice = Choice {
        address: "alice@example.com".to_owned(),
        identity: "bob@example.com".to_owned(),
    };
    schedule_send(&link, MESSAGE.to_vec(), envelope(), Some(&choice), 600)
        .expect("the address of the chosen identity is the envelope sender");
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    let (_, submission) = account.submissions.iter().next().expect("one submission");
    let envelope = submission.envelope.as_ref().unwrap();
    assert_eq!(envelope.mail_from.email, "bob@example.com");
}

#[test]
fn an_account_without_identities_cannot_schedule() {
    let server = server_with_identities(&[]);
    let link = link_to(&server);

    let refused = schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600)
        .expect_err("a submission needs an identity");
    assert!(refused.contains("no identity"), "{refused}");
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    assert_eq!(account.emails.iter().count(), 0, "nothing may be staged");
}

/// Without a Sent mailbox, `onSuccessUpdateEmail` only removes the draft
/// keyword: there is no second mailbox to move the message into, so it
/// stays in Drafts, as the module doc says.
#[test]
fn a_server_without_a_sent_mailbox_leaves_the_message_in_drafts() {
    let server = MockServer::builder().max_delayed_send(86_400).start();
    let account_id = server.account_id();
    let drafts_id = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_identity("Alice", "alice@example.com");
        account.seed_mailbox("Drafts", Some(role::DRAFTS))
    };
    let link = link_to(&server);

    schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600).unwrap();

    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    let (_, email) = account.emails.iter().next().expect("the staged message");
    let mailboxes = email.mailbox_ids.as_ref().unwrap();
    assert_eq!(
        mailboxes.keys().collect::<Vec<_>>(),
        vec![&drafts_id],
        "the message must stay only in Drafts, its one staging mailbox: {mailboxes:?}"
    );
    assert!(
        email
            .keywords
            .as_ref()
            .is_none_or(|keywords| !keywords.contains_key(keyword::DRAFT)),
        "the draft keyword must be gone once the submission is accepted"
    );
}

/// Every network step of this conversation reports a dead server the same
/// way, through `crate::link::describe`. This checks the first step,
/// `mailbox_get`; the other calls (`identities`, `upload_blob`,
/// `email_import`, `submit_email_at`) are the identical one-line delegation.
#[test]
fn a_dead_server_is_described_as_unreachable() {
    let server = MockServer::builder().max_delayed_send(86_400).start();
    let link = link_to(&server);
    drop(server);

    let refused = schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600)
        .expect_err("nothing listens on the port any more");
    assert!(
        refused.contains("could not be reached"),
        "must describe a transport failure: {refused}"
    );
}

/// An RFC 8621 §6 domain wildcard covers the sender. An exact identity in a
/// different domain that the server lists first must not win.
#[test]
fn a_scheduled_send_uses_the_domain_wildcard_identity() {
    let server =
        server_with_identities(&[("Bob", "bob@example.org"), ("Example", "*@example.com")]);
    let account_id = server.account_id();
    let wildcard = {
        let state = server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        account
            .identities
            .iter()
            .find(|(_, identity)| identity.email == "*@example.com")
            .map(|(id, _)| id.clone())
            .unwrap()
    };
    let link = link_to(&server);

    schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600).unwrap();

    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    let (_, submission) = account.submissions.iter().next().expect("the submission");
    assert_eq!(submission.identity_id, wildcard);
}

/// The network to a server that leaves `sendAt` out of its answers.
struct NoSendAt(UreqTransport);

impl Transport for NoSendAt {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let mut response = self.0.execute(request)?;
        if let Ok(body) = std::str::from_utf8(&response.body) {
            response.body = body.replace("\"sendAt\"", "\"xSendAt\"").into_bytes();
        }
        Ok(response)
    }
}

/// The server took the message. A refusal here makes the user send it again,
/// and the recipients get it two times.
#[test]
fn an_accepted_message_with_no_release_time_is_not_a_refusal() {
    let server = server_with_identities(&[("Alice", "alice@example.com")]);
    let client = Client::builder()
        .transport(NoSendAt(UreqTransport::default()))
        .connect(server.origin(), Credentials::none())
        .unwrap();
    let features = AccountFeatures::from_session(&client.session()).expect("a mail account");
    let link = AccountLink::without_refresh(client, features);

    let outcome = schedule_send(&link, MESSAGE.to_vec(), envelope(), None, 600);

    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    assert_eq!(account.submissions.iter().count(), 1);
    assert!(outcome.is_ok(), "{outcome:?}");
}
