// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! `MailSync::transfer_as` against a mock server with an own and a shared
//! account: the `Email/copy` path and its answers.

use jmap_mail_sync::{Filing, OtherAccount};
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::mail::{keyword, role};

mod common;
use common::Fixture;

/// A message in the own Inbox, and an Archive in a shared account.
struct Accounts {
    fixture: Fixture,
    shared: Id,
    own_inbox: Id,
    shared_archive: Id,
    uid: Id,
}

impl Accounts {
    fn start() -> Self {
        Self::started_with(MockServer::builder())
    }

    fn started_with(builder: MockServerBuilder) -> Self {
        let fixture = Fixture::started_with(builder);
        let shared = Id::new("shared-account");
        let own_inbox = fixture.seed_mailbox("Inbox", Some(role::INBOX));
        let uid = fixture.edit(|account| {
            account.seed_email(
                EmailSeed::new(
                    own_inbox.clone(),
                    ("Alice", "alice@example.com"),
                    "Transferred",
                    "text",
                    "2026-01-15T09:00:00Z",
                )
                .keyword(keyword::SEEN),
            )
        });
        let shared_archive = {
            let state = fixture.server.state();
            let mut state = state.lock().unwrap();
            let sharer = state.add_account(shared.clone(), "Bob");
            sharer.is_personal = false;
            sharer.seed_mailbox("Archive", None)
        };
        Self {
            fixture,
            shared,
            own_inbox,
            shared_archive,
            uid,
        }
    }

    fn move_to_shared(&self) -> Id {
        let filing = Filing::moved(self.own_inbox.clone(), self.shared_archive.clone())
            .into_other_account(OtherAccount::Shared(self.shared.clone()));
        self.fixture
            .sync()
            .transfer_as(&self.fixture.account_id, &self.uid, &filing)
            .expect("the message moves into the shared account")
    }

    fn calls(&self) -> Vec<String> {
        self.fixture.server.method_calls()
    }

    /// The mailboxes and keywords of `id` in the shared account.
    fn shared_email(&self, id: &Id) -> Option<(Vec<Id>, Vec<String>)> {
        let state = self.fixture.server.state();
        let state = state.lock().unwrap();
        let email = state.account(&self.shared)?.emails.get(id)?.clone();
        let mailboxes = email.mailbox_ids.unwrap_or_default().into_keys().collect();
        let keywords = email.keywords.unwrap_or_default().into_keys().collect();
        Some((mailboxes, keywords))
    }

    fn own_has(&self, id: &Id) -> bool {
        self.fixture
            .edit(|account| account.emails.get(id).is_some())
    }
}

#[test]
fn a_move_into_a_shared_account_uses_email_copy() {
    let accounts = Accounts::start();

    let arrived = accounts.move_to_shared();

    let calls = accounts.calls();
    assert!(
        calls.iter().any(|call| call == "Email/copy"),
        "calls: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|call| call == "Blob/copy" || call == "Email/import"),
        "the server copied the message, so no other path ran; calls: {calls:?}"
    );
    assert_eq!(
        accounts.shared_email(&arrived),
        Some((
            vec![accounts.shared_archive.clone()],
            vec![keyword::SEEN.to_owned()]
        )),
        "the copy is in the shared Archive with the keywords of the original"
    );
    assert!(
        !accounts.own_has(&accounts.uid),
        "a move removes the original"
    );
}

#[test]
fn a_refused_email_copy_takes_the_next_path() {
    let accounts = Accounts::started_with(
        MockServer::builder().refuse_email_copy("accountNotSupportedByMethod"),
    );

    let arrived = accounts.move_to_shared();

    let calls = accounts.calls();
    assert!(
        calls.iter().any(|call| call == "Email/copy")
            && calls.iter().any(|call| call == "Blob/copy"),
        "calls: {calls:?}"
    );
    assert_eq!(
        accounts
            .shared_email(&arrived)
            .map(|(mailboxes, _)| mailboxes),
        Some(vec![accounts.shared_archive.clone()])
    );
    assert!(
        !accounts.own_has(&accounts.uid),
        "a move removes the original"
    );
}

#[test]
fn an_email_copy_that_names_an_existing_message_files_that_message() {
    let existing = Id::new("E1");
    let accounts =
        Accounts::started_with(MockServer::builder().email_copy_already_exists(existing.clone()));
    let shared_inbox = {
        let state = accounts.fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.account_mut(&accounts.shared).unwrap();
        let inbox = sharer.seed_mailbox("Inbox", None);
        let seeded = sharer.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Alice", "alice@example.com"),
            "Transferred",
            "text",
            "2026-01-15T09:00:00Z",
        ));
        assert_eq!(seeded, existing, "the knob names this message");
        inbox
    };

    let arrived = accounts.move_to_shared();

    assert_eq!(arrived, existing);
    let calls = accounts.calls();
    assert!(
        !calls.iter().any(|call| call == "Blob/copy"),
        "calls: {calls:?}"
    );
    let (mut mailboxes, _) = accounts.shared_email(&existing).unwrap();
    mailboxes.sort();
    let mut expected = vec![shared_inbox, accounts.shared_archive.clone()];
    expected.sort();
    assert_eq!(
        mailboxes, expected,
        "the message is also in the Archive now"
    );
    assert!(
        !accounts.own_has(&accounts.uid),
        "a move removes the original"
    );
}

#[test]
fn an_email_copy_that_names_a_missing_message_takes_the_next_path() {
    let accounts = Accounts::started_with(MockServer::builder().email_copy_already_exists("gone"));

    let arrived = accounts.move_to_shared();

    assert_ne!(arrived, Id::new("gone"));
    let calls = accounts.calls();
    assert!(
        calls.iter().any(|call| call == "Blob/copy"),
        "calls: {calls:?}"
    );
    assert_eq!(
        accounts
            .shared_email(&arrived)
            .map(|(mailboxes, _)| mailboxes),
        Some(vec![accounts.shared_archive.clone()])
    );
    assert!(
        !accounts.own_has(&accounts.uid),
        "a move removes the original"
    );
}
