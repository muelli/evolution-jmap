// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The refusals of an envelope sender by `EmailSubmission/set`.

use jmap_client::{Client, Credentials, Error};
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::error::SetError;
use jmap_proto::mail::{Envelope, EnvelopeAddress};

/// Submits a message of an account with the identity `alice@example.com`, with
/// `mail_from` as the envelope sender.
fn submit(builder: MockServerBuilder, mail_from: &str) -> Result<(), SetError> {
    let server = builder.start();
    let account_id = server.account_id();
    let (identity, email) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let drafts = account.seed_mailbox("Drafts", Some("drafts"));
        let email = account.seed_email(EmailSeed::new(
            drafts,
            ("Other", "other@example.com"),
            "Hello",
            "body",
            "2026-01-15T09:00:00Z",
        ));
        (account.seed_identity("Alice", "alice@example.com"), email)
    };
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let envelope = Envelope::new(
        EnvelopeAddress::new(mail_from),
        [EnvelopeAddress::new("bob@example.com")],
    );
    match client.submit_email(&account_id, &email, &identity, Some(envelope), None) {
        Ok(_) => Ok(()),
        Err(Error::Set(refusal)) => Err(refusal),
        Err(error) => panic!("not a refusal: {error}"),
    }
}

#[test]
fn any_mail_from_is_accepted_by_default() {
    submit(MockServer::builder(), "other@example.com").expect("no check");
}

#[test]
fn a_mail_from_that_is_not_the_identity_is_refused_on_request() {
    let checks = || MockServer::builder().submission_checks_mail_from();
    let refusal = submit(checks(), "other@example.com").expect_err("a different address");
    assert_eq!(refusal.error_type, "forbiddenFrom");
    assert_eq!(
        refusal.description.as_deref(),
        Some("Envelope mailFrom does not match identity email address.")
    );
    submit(checks(), "Alice@example.com").expect("the address of the identity");
}

#[test]
fn a_rejected_mail_from_carries_the_smtp_reply() {
    let builder = MockServer::builder().reject_mail_from("550 5.7.1 Not today.");
    let refusal = submit(builder, "alice@example.com").expect_err("the policy refuses");
    assert_eq!(refusal.error_type, "forbiddenMailFrom");
    assert_eq!(
        refusal.description.as_deref(),
        Some("Server rejected MAIL-FROM: 550 5.7.1 Not today.")
    );
}
