// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The implicit `Email/set` answer of an accepted `EmailSubmission/set`
//! (RFC 8621 Section 7.5). The message went out, so no failure of the update
//! can be a failure of the submission.

use jmap_blocking::{Client, Credentials, Error, SubmittedEmail};
use jmap_mock::{EmailSeed, MockServer, SubmissionUpdateFault};
use jmap_proto::Id;
use jmap_proto::mail::{keyword, role};
use serde_json::{Value, json};

struct Fixture {
    server: MockServer,
    client: Client,
    account: Id,
    identity: Id,
    email: Id,
    patch: Value,
}

fn fixture() -> Fixture {
    let server = MockServer::builder().start();
    let account = server.account_id();
    let (identity, email, patch) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account).unwrap();
        let identity = account.seed_identity("Alice", "alice@example.com");
        let drafts = account.seed_mailbox("Drafts", Some(role::DRAFTS));
        let sent = account.seed_mailbox("Sent", Some(role::SENT));
        let mut seed = EmailSeed::new(
            drafts.clone(),
            ("Alice", "alice@example.com"),
            "Ping",
            "Hello",
            "2026-01-01T00:00:00Z",
        );
        seed.keywords = vec![keyword::DRAFT.to_owned()];
        let email = account.seed_email(seed);
        let patch = json!({
            format!("keywords/{}", keyword::DRAFT): null,
            format!("mailboxIds/{drafts}"): null,
            format!("mailboxIds/{sent}"): true,
        });
        (identity, email, patch)
    };
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    Fixture {
        server,
        client,
        account,
        identity,
        email,
        patch,
    }
}

impl Fixture {
    fn fail_update(&self, fault: SubmissionUpdateFault) {
        let state = self.server.state();
        state.lock().unwrap().fail_next_submission_update = Some(fault);
    }

    fn submit(&self) -> SubmittedEmail {
        self.client
            .submit_email_and_update(
                &self.account,
                &self.email,
                &self.identity,
                None,
                Some(self.patch.clone()),
            )
            .expect("the server sent the message")
    }

    fn submitted(&self) -> usize {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state.account(&self.account).unwrap().outbox.len()
    }
}

#[test]
fn an_update_that_fails_as_a_method_is_no_failed_submission() {
    let f = fixture();
    f.fail_update(SubmissionUpdateFault::Method("serverFail".to_owned()));

    let submission = f
        .client
        .submit_email(
            &f.account,
            &f.email,
            &f.identity,
            None,
            Some(f.patch.clone()),
        )
        .expect("the server sent the message");

    assert_eq!(submission.email_id, f.email);
    assert_eq!(f.submitted(), 1);
}

#[test]
fn an_applied_update_reports_no_error() {
    let f = fixture();
    let submitted = f.submit();
    assert!(submitted.update_error.is_none(), "{submitted:?}");
    assert_eq!(submitted.submission.email_id, f.email);
}

#[test]
fn a_refused_update_names_its_reason() {
    let f = fixture();
    f.fail_update(SubmissionUpdateFault::NotUpdated("overQuota".to_owned()));
    let submitted = f.submit();
    assert!(
        matches!(&submitted.update_error, Some(Error::Set(error)) if error.error_type == "overQuota"),
        "{submitted:?}"
    );
    assert_eq!(f.submitted(), 1);
}

#[test]
fn an_update_that_fails_as_a_method_names_its_reason() {
    let f = fixture();
    f.fail_update(SubmissionUpdateFault::Method("serverFail".to_owned()));
    let submitted = f.submit();
    assert!(
        matches!(&submitted.update_error, Some(Error::Method(error)) if error.error_type == "serverFail"),
        "{submitted:?}"
    );
}

#[test]
fn a_refused_submission_is_still_an_error() {
    let f = fixture();
    let refused = f.client.submit_email_and_update(
        &f.account,
        &f.email,
        &Id::new("no-such-identity"),
        None,
        Some(f.patch.clone()),
    );
    assert!(matches!(refused, Err(Error::Set(_))), "{refused:?}");
    assert_eq!(f.submitted(), 0);
}
