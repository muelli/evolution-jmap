// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `Email/copy` (RFC 8621 Section 4.7) between two accounts of the mock.

use jmap_client::{Client, Credentials, Error};
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::error::{method, set};
use jmap_proto::mail::Email;
use jmap_proto::methods::CopyRequest;

const RAW: &[u8] = b"From: Alice <alice@example.com>\r\nSubject: Copied\r\n\r\nbody\r\n";

struct Accounts {
    server: MockServer,
    client: Client,
    own: Id,
    shared: Id,
    own_inbox: Id,
    shared_inbox: Id,
    uid: Id,
}

impl Accounts {
    fn start(builder: MockServerBuilder) -> Self {
        let server = builder.start();
        let own = server.account_id();
        let shared = Id::new("shared-account");
        let (own_inbox, shared_inbox, uid) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&own).unwrap();
            let own_inbox = account.seed_mailbox("Inbox", Some("inbox"));
            let uid = account.seed_email(
                EmailSeed::new(
                    own_inbox.clone(),
                    ("Alice", "alice@example.com"),
                    "Copied",
                    "body",
                    "2026-01-15T09:00:00Z",
                )
                .keyword("$seen")
                .raw_source(RAW.to_vec()),
            );
            let sharer = state.add_account(shared.clone(), "Bob");
            sharer.is_personal = false;
            let shared_inbox = sharer.seed_mailbox("Inbox", None);
            (own_inbox, shared_inbox, uid)
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        Self {
            server,
            client,
            own,
            shared,
            own_inbox,
            shared_inbox,
            uid,
        }
    }

    fn copy_into(&self, mailbox: &Id) -> CopyRequest<Email> {
        CopyRequest::new(self.own.clone(), self.shared.clone()).copy_object(
            "c",
            Email::new()
                .with_id(self.uid.clone())
                .in_mailbox(mailbox.clone()),
        )
    }

    fn own_has(&self, id: &Id) -> bool {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state.account(&self.own).unwrap().emails.get(id).is_some()
    }
}

#[test]
fn a_copy_gets_a_new_id_its_own_blob_and_the_keywords_of_the_original() {
    let accounts = Accounts::start(MockServer::builder());

    let response = accounts
        .client
        .email_copy(&accounts.copy_into(&accounts.shared_inbox))
        .unwrap();

    let created = response.created.unwrap().remove("c").unwrap();
    let id = created.id.unwrap();
    let blob = created.blob_id.unwrap();
    let copy = accounts
        .client
        .email_get(
            &accounts.shared,
            std::slice::from_ref(&id),
            Some(&["keywords", "receivedAt", "mailboxIds"]),
        )
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(
        copy.keywords.unwrap().into_keys().collect::<Vec<_>>(),
        ["$seen"]
    );
    assert_eq!(copy.received_at.unwrap().as_str(), "2026-01-15T09:00:00Z");
    assert_eq!(
        copy.mailbox_ids.unwrap().into_keys().collect::<Vec<_>>(),
        std::slice::from_ref(&accounts.shared_inbox)
    );
    let bytes = accounts
        .client
        .download_blob(&accounts.shared, &blob, "copy.eml", 1 << 20)
        .unwrap();
    assert_eq!(bytes, RAW, "the blob is in the account of the copy");
    assert!(accounts.own_has(&accounts.uid), "a copy keeps the original");
}

#[test]
fn an_unknown_message_or_mailbox_is_not_copied() {
    let accounts = Accounts::start(MockServer::builder());
    let request = accounts.copy_into(&Id::new("nowhere")).copy_object(
        "gone",
        Email::new()
            .with_id("missing")
            .in_mailbox(accounts.shared_inbox.clone()),
    );

    let response = accounts.client.email_copy(&request).unwrap();

    assert!(response.created.is_none());
    let refusals = response.not_created.unwrap();
    assert_eq!(refusals["c"].error_type, set::INVALID_PROPERTIES);
    assert_eq!(refusals["gone"].error_type, set::NOT_FOUND);
}

#[test]
fn on_success_destroy_original_removes_the_original() {
    let accounts = Accounts::start(MockServer::builder());
    let request = accounts
        .copy_into(&accounts.shared_inbox)
        .on_success_destroy_original();

    accounts.client.email_copy(&request).unwrap();

    assert!(!accounts.own_has(&accounts.uid));
}

#[test]
fn a_copy_into_the_same_account_is_refused() {
    let accounts = Accounts::start(MockServer::builder());
    let request = CopyRequest::new(accounts.own.clone(), accounts.own.clone()).copy_object(
        "c",
        Email::new()
            .with_id(accounts.uid.clone())
            .in_mailbox(accounts.own_inbox.clone()),
    );

    let error = accounts.client.email_copy(&request).unwrap_err();

    assert!(
        matches!(&error, Error::Method(refusal) if refusal.error_type == method::INVALID_ARGUMENTS),
        "{error:?}"
    );
}

#[test]
fn the_knobs_refuse_the_call_or_name_an_existing_message() {
    let refused = Accounts::start(MockServer::builder().refuse_email_copy("forbidden"));
    let error = refused
        .client
        .email_copy(&refused.copy_into(&refused.shared_inbox))
        .unwrap_err();
    assert!(
        matches!(&error, Error::Method(refusal) if refusal.error_type == "forbidden"),
        "{error:?}"
    );

    let existing = Accounts::start(MockServer::builder().email_copy_already_exists("E9"));
    let response = existing
        .client
        .email_copy(&existing.copy_into(&existing.shared_inbox))
        .unwrap();
    let refusal = &response.not_created.unwrap()["c"];
    assert_eq!(refusal.error_type, set::ALREADY_EXISTS);
    assert_eq!(refusal.extra["existingId"], "E9");
}

#[test]
fn fail_next_method_with_status_answers_one_email_copy_with_sign_in_failure() {
    let accounts =
        Accounts::start(MockServer::builder().fail_next_method_with_status("Email/copy", 401));

    // Other methods succeed and do not consume the Email/copy fault.
    let fetched = accounts
        .client
        .email_get(
            &accounts.own,
            std::slice::from_ref(&accounts.uid),
            Some(&["id"]),
        )
        .unwrap();
    assert_eq!(fetched.len(), 1);

    let error = accounts
        .client
        .email_copy(&accounts.copy_into(&accounts.shared_inbox))
        .unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Http {
                status: 401,
                problem: Some(problem),
            } if problem.error_type == "urn:ietf:params:jmap:error:unauthorized"
        ),
        "expected HTTP 401 unauthorized, got {error:?}"
    );
    assert!(error.is_unauthorized());
    assert_eq!(accounts.server.unauthorized_responses(), 1);
    assert!(
        accounts
            .server
            .method_calls()
            .iter()
            .any(|call| call == "Email/copy"),
        "failed attempt is still recorded in method_calls"
    );
    let shared_count = {
        let state = accounts.server.state();
        let state = state.lock().unwrap();
        state.account(&accounts.shared).unwrap().emails.len()
    };
    assert_eq!(shared_count, 0, "failed Email/copy must not create a copy");

    // The knob is one-shot: the next Email/copy succeeds normally.
    let response = accounts
        .client
        .email_copy(&accounts.copy_into(&accounts.shared_inbox))
        .unwrap();
    assert!(response.created.unwrap().contains_key("c"));
}

#[test]
fn fail_next_method_with_status_armed_at_runtime_fails_one_email_copy_with_503() {
    let accounts = Accounts::start(MockServer::builder());
    accounts
        .server
        .fail_next_method_with_status("Email/copy", 503);

    let error = accounts
        .client
        .email_copy(&accounts.copy_into(&accounts.shared_inbox))
        .unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Http {
                status: 503,
                problem: Some(problem),
            } if problem.status == Some(503)
        ),
        "expected HTTP 503 failure, got {error:?}"
    );
    assert!(
        !matches!(error, Error::Method(_) | Error::Set(_)),
        "must not be a Method or Set error"
    );

    // One-shot: a second call succeeds.
    let response = accounts
        .client
        .email_copy(&accounts.copy_into(&accounts.shared_inbox))
        .unwrap();
    assert!(response.created.unwrap().contains_key("c"));
}
