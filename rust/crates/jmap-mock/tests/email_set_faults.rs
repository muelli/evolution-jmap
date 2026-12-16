// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One-shot `SetError` fault knobs for `Email/set` updates and destroys.

use jmap_client::{Client, Credentials, Error};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::error::set;
use jmap_proto::mail::Email;
use jmap_proto::methods::SetRequest;
use serde_json::json;

struct Fixture {
    server: MockServer,
    client: Client,
    account: Id,
    inbox: Id,
    first: Id,
    second: Id,
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder().start();
        let account = server.account_id();
        let (inbox, first, second) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let acc = state.account_mut(&account).unwrap();
            let inbox = acc.seed_mailbox("Inbox", Some("inbox"));
            let first = acc.seed_email(
                EmailSeed::new(
                    inbox.clone(),
                    ("Alice", "alice@example.com"),
                    "First",
                    "body one",
                    "2026-01-15T09:00:00Z",
                )
                .keyword("$seen"),
            );
            let second = acc.seed_email(
                EmailSeed::new(
                    inbox.clone(),
                    ("Bob", "bob@example.com"),
                    "Second",
                    "body two",
                    "2026-01-15T10:00:00Z",
                )
                .keyword("$seen"),
            );
            (inbox, first, second)
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        Self {
            server,
            client,
            account,
            inbox,
            first,
            second,
        }
    }

    fn has_email(&self, id: &Id) -> bool {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&self.account)
            .unwrap()
            .emails
            .get(id)
            .is_some()
    }

    fn has_keyword(&self, id: &Id, keyword: &str) -> bool {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&self.account)
            .unwrap()
            .emails
            .get(id)
            .and_then(|email| email.keywords.as_ref())
            .is_some_and(|keywords| keywords.contains_key(keyword))
    }
}

#[test]
fn fail_next_email_set_destroy_fails_one_named_id_with_custom_set_error() {
    let fixture = Fixture::start();
    fixture
        .server
        .fail_next_email_set_destroy(fixture.first.clone(), set::FORBIDDEN);

    // An update of the same id does not consume the destroy fault.
    fixture
        .client
        .email_update(
            &fixture.account,
            &fixture.first,
            json!({ "keywords/$flagged": true }),
        )
        .unwrap();
    assert!(fixture.has_keyword(&fixture.first, "$flagged"));

    // Destroying a different id succeeds and leaves the fault armed.
    fixture
        .client
        .email_destroy(&fixture.account, &fixture.second)
        .unwrap();
    assert!(!fixture.has_email(&fixture.second));

    // A stateMismatch Email/set does not consume the armed destroy fault.
    let bad_state = SetRequest::<Email>::new(fixture.account.clone())
        .if_in_state("bogus-state")
        .destroy(fixture.first.clone());
    let err = fixture.client.email_set(&bad_state).unwrap_err();
    assert!(
        err.is_state_mismatch(),
        "expected stateMismatch, got {err:?}"
    );

    // The matching destroy fails with the configured SetError, not notFound.
    let err = fixture
        .client
        .email_destroy(&fixture.account, &fixture.first)
        .unwrap_err();
    assert!(
        matches!(&err, Error::Set(set_err) if set_err.error_type == set::FORBIDDEN),
        "expected SetError forbidden, got {err:?}"
    );
    assert!(
        fixture.has_email(&fixture.first),
        "failed destroy must keep the email"
    );

    // One-shot: the next destroy of the same id succeeds.
    fixture
        .client
        .email_destroy(&fixture.account, &fixture.first)
        .unwrap();
    assert!(!fixture.has_email(&fixture.first));
    let _ = &fixture.inbox;
}

#[test]
fn fail_next_email_set_update_fails_one_named_id_with_custom_set_error() {
    let fixture = Fixture::start();
    fixture
        .server
        .fail_next_email_set_update(fixture.first.clone(), set::FORBIDDEN);

    // Updating a different id succeeds and leaves the fault armed.
    fixture
        .client
        .email_update(
            &fixture.account,
            &fixture.second,
            json!({ "keywords/$flagged": true }),
        )
        .unwrap();
    assert!(fixture.has_keyword(&fixture.second, "$flagged"));

    // A stateMismatch Email/set does not consume the armed update fault.
    let bad_state = SetRequest::<Email>::new(fixture.account.clone())
        .if_in_state("bogus-state")
        .update(fixture.first.clone(), json!({ "keywords/$flagged": true }));
    let err = fixture.client.email_set(&bad_state).unwrap_err();
    assert!(
        err.is_state_mismatch(),
        "expected stateMismatch, got {err:?}"
    );

    // The matching update fails with the configured SetError, not notFound.
    let err = fixture
        .client
        .email_update(
            &fixture.account,
            &fixture.first,
            json!({ "keywords/$flagged": true }),
        )
        .unwrap_err();
    assert!(
        matches!(&err, Error::Set(set_err) if set_err.error_type == set::FORBIDDEN),
        "expected SetError forbidden, got {err:?}"
    );
    assert!(
        !fixture.has_keyword(&fixture.first, "$flagged"),
        "failed update must not mutate the email"
    );

    // One-shot: the next update of the same id succeeds.
    fixture
        .client
        .email_update(
            &fixture.account,
            &fixture.first,
            json!({ "keywords/$flagged": true }),
        )
        .unwrap();
    assert!(fixture.has_keyword(&fixture.first, "$flagged"));

    // Destroying the id still succeeds unaffected.
    fixture
        .client
        .email_destroy(&fixture.account, &fixture.first)
        .unwrap();
    assert!(!fixture.has_email(&fixture.first));
}
