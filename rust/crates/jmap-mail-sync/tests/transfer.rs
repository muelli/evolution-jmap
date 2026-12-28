// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `MailSync::transfer_as` against a mock server with an own and a shared
//! account: the `Email/copy` path and its answers.

use std::thread;
use std::time::Duration;

use jmap_client::{Client, Credentials};
use jmap_mail_sync::{Filing, MailCheck, MailSync, MessageUpdate, OtherAccount, SyncError};
use jmap_mock::{EmailSeed, HoldPoint, MockServer, MockServerBuilder};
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

/// [`MailSync::transfer_as`] maps a `notFound` refusal of the fallback
/// transfer to [`SyncError::NoSuchMessage`] (the race below covers that
/// case), but any other `Set` refusal of `Email/import` is a generic
/// failure: the message was not missing, the import itself was refused.
#[test]
fn an_import_refusal_in_the_fallback_path_is_not_treated_as_a_missing_message() {
    let accounts = Accounts::started_with(
        MockServer::builder()
            .email_copy_already_exists("gone")
            .reject_email_import(jmap_proto::error::set::INVALID_PROPERTIES),
    );
    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));

    let error = accounts
        .fixture
        .sync()
        .transfer_as(&accounts.fixture.account_id, &accounts.uid, &filing)
        .expect_err("a refused import must fail the transfer");

    match error {
        SyncError::Client(_) => {}
        other => panic!("expected a generic client error, not {other}"),
    }
}

/// A real race: another client destroys the original between
/// `copy_email_as`'s own `Email/get` check (whose answer is already
/// computed and held here, before it reaches the wire) and the fallback
/// transfer's own, later `Email/get` of the same id. That second call finds
/// nothing and synthesizes a `notFound` `Set` error; `transfer_as` must
/// report that as `SyncError::NoSuchMessage`, not a generic client error.
#[test]
fn a_message_destroyed_between_the_copy_check_and_the_fallback_transfer_is_no_such_message() {
    let accounts = Accounts::started_with(MockServer::builder().email_copy_already_exists("gone"));
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/get", HoldPoint::BeforeResponse);

    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
    let account_id = accounts.fixture.account_id.clone();
    let uid = accounts.uid.clone();
    let sync = accounts.fixture.sync();
    let moved = thread::spawn(move || sync.transfer_as(&account_id, &uid, &filing));

    hold.wait_until_held(Duration::from_secs(5));
    accounts.fixture.edit(|account| {
        account.emails.transaction(|txn| {
            txn.destroy(&accounts.uid);
        });
    });
    hold.release();

    let error = moved
        .join()
        .unwrap()
        .expect_err("the fallback transfer must not find the destroyed message");
    match error {
        SyncError::NoSuchMessage(id) => assert_eq!(id, accounts.uid),
        other => panic!("expected NoSuchMessage, not {other}"),
    }
}

/// `copy_email_as` copies the message first, then removes the original.
/// Another client can remove that same original between the two calls; the
/// server then answers the removal with `notFound`. The move already
/// happened (the copy exists), so this must still succeed, not fail the
/// transfer.
#[test]
fn a_message_destroyed_between_the_copy_and_its_own_removal_still_succeeds() {
    let accounts = Accounts::start();
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/copy", HoldPoint::BeforeResponse);

    let arrived = {
        let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
            .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
        let account_id = accounts.fixture.account_id.clone();
        let uid = accounts.uid.clone();
        let sync = accounts.fixture.sync();
        let moved = thread::spawn(move || sync.transfer_as(&account_id, &uid, &filing));

        hold.wait_until_held(Duration::from_secs(5));
        accounts.fixture.edit(|account| {
            account.emails.transaction(|txn| {
                txn.destroy(&accounts.uid);
            });
        });
        hold.release();

        moved.join().unwrap().expect(
            "another client's removal of the already-copied original must not fail the move",
        )
    };

    assert_eq!(
        accounts
            .shared_email(&arrived)
            .map(|(mailboxes, _)| mailboxes),
        Some(vec![accounts.shared_archive.clone()]),
        "the copy still landed in the shared Archive"
    );
}

/// `copy_email_as` treats only a `Method` or `Set` answer to `Email/copy` as
/// a refusal that falls back to the next path. Any other failure, such as a
/// transport timeout, must fail the move, not look like a clean refusal.
#[test]
fn a_transport_failure_during_email_copy_is_not_treated_as_a_refusal() {
    let accounts = Accounts::start();
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/copy", HoldPoint::BeforeResponse);
    let client = Client::builder()
        .read_timeout(Duration::from_millis(200))
        .connect(accounts.fixture.server.origin(), Credentials::none())
        .expect("the client connects");
    let sync = MailSync::new(client, accounts.fixture.account_id.clone());
    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));

    let error = sync
        .transfer_as(&accounts.fixture.account_id, &accounts.uid, &filing)
        .expect_err("a held Email/copy response must time out, not look like a refusal");

    match error {
        SyncError::Client(_) => {}
        other => panic!("expected a generic client error, not {other}"),
    }
    drop(hold);
}

/// After `Email/copy` succeeds, `copy_email_as` removes the original. A
/// `notFound` there means another client removed it first, so the move
/// still succeeds (see the race test above). Any other `Set` refusal of
/// that removal, such as a write access refusal, must fail the move.
#[test]
fn a_non_not_found_refusal_of_the_original_removal_fails_the_move() {
    let accounts = Accounts::started_with(
        MockServer::builder().reject_email_destroy(jmap_proto::error::set::FORBIDDEN),
    );

    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
    let error = accounts
        .fixture
        .sync()
        .transfer_as(&accounts.fixture.account_id, &accounts.uid, &filing)
        .expect_err("a forbidden removal of the original must fail the move");

    match error {
        SyncError::Client(jmap_client::Error::Set(set_error)) => {
            assert_eq!(set_error.error_type, jmap_proto::error::set::FORBIDDEN);
        }
        other => panic!("expected a forbidden Set error, not {other}"),
    }
    let calls = accounts.calls();
    assert!(
        calls.iter().any(|call| call == "Email/copy"),
        "the copy itself must still have happened; calls: {calls:?}"
    );
}

/// A sign-in failure of `Email/copy` is not an answer about the copy path.
/// The move fails with that error and does not try `Blob/copy`.
#[test]
fn a_sign_in_failure_of_email_copy_fails_the_move() {
    let accounts = Accounts::start();
    accounts
        .fixture
        .server
        .fail_next_method_with_status("Email/copy", 401);

    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
    let error = accounts
        .fixture
        .sync()
        .transfer_as(&accounts.fixture.account_id, &accounts.uid, &filing)
        .expect_err("a refused sign-in must fail the move");

    match error {
        SyncError::Client(error) => assert!(error.is_unauthorized(), "{error}"),
        other => panic!("expected the sign-in failure, not {other}"),
    }
    let calls = accounts.calls();
    assert!(
        !calls.iter().any(|call| call == "Blob/copy"),
        "a sign-in failure must not start the next path; calls: {calls:?}"
    );
    assert!(accounts.own_has(&accounts.uid), "the original stays");
}

/// An original in two mailboxes is taken out of the source by `Email/set`
/// update, not destroyed. A refusal of that update other than `notFound`
/// fails the move, so the user does not see a move that did not happen.
#[test]
fn a_refused_update_of_an_original_in_two_mailboxes_fails_the_move() {
    let accounts = Accounts::start();
    let own_archive = accounts.fixture.seed_mailbox("Archive", None);
    accounts.fixture.edit(|account| {
        account
            .emails
            .get_mut(&accounts.uid)
            .expect("the seeded message")
            .mailbox_ids = Some(
            [
                (accounts.own_inbox.clone(), true),
                (own_archive.clone(), true),
            ]
            .into_iter()
            .collect(),
        );
    });
    accounts
        .fixture
        .server
        .fail_next_email_set_update(accounts.uid.clone(), jmap_proto::error::set::FORBIDDEN);

    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
    let error = accounts
        .fixture
        .sync()
        .transfer_as(&accounts.fixture.account_id, &accounts.uid, &filing)
        .expect_err("a forbidden update of the original must fail the move");

    match error {
        SyncError::Client(jmap_client::Error::Set(set_error)) => {
            assert_eq!(set_error.error_type, jmap_proto::error::set::FORBIDDEN);
        }
        other => panic!("expected a forbidden Set error, not {other}"),
    }
    let calls = accounts.calls();
    assert!(
        calls.iter().any(|call| call == "Email/copy"),
        "the copy itself happened; calls: {calls:?}"
    );
    assert!(
        accounts.own_has(&accounts.uid),
        "the original is still in its source mailbox"
    );
}

/// Another client files the original into a second mailbox while the copy
/// runs. The move must take the original out of the Inbox only.
#[test]
fn a_mailbox_another_client_adds_during_the_copy_keeps_the_original() {
    let accounts = Accounts::start();
    let own_archive = accounts.fixture.seed_mailbox("Archive", None);
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/copy", HoldPoint::BeforeResponse);

    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
    let account_id = accounts.fixture.account_id.clone();
    let uid = accounts.uid.clone();
    let sync = accounts.fixture.sync();
    let moved = thread::spawn(move || sync.transfer_as(&account_id, &uid, &filing));

    hold.wait_until_held(Duration::from_secs(5));
    accounts.fixture.edit(|account| {
        account.emails.transaction(|txn| {
            let mut email = txn.get(&accounts.uid).expect("the seeded message").clone();
            email
                .mailbox_ids
                .get_or_insert_default()
                .insert(own_archive.clone(), true);
            txn.update(&accounts.uid, email);
        });
    });
    hold.release();
    moved.join().unwrap().expect("the move succeeds");

    let left = accounts.fixture.edit(|account| {
        account
            .emails
            .get(&accounts.uid)
            .and_then(|email| email.mailbox_ids.clone())
    });
    assert_eq!(
        left.map(|ids| ids.into_keys().collect::<Vec<_>>()),
        Some(vec![own_archive]),
        "the move destroyed a message that another client filed into Archive"
    );
}

/// Another client takes the original out of its second mailbox while the
/// copy runs. The server refuses an update that leaves the original in no
/// mailbox, so the move reads again and destroys the original.
#[test]
fn an_original_another_client_takes_out_of_its_other_mailbox_during_the_copy_is_destroyed() {
    let accounts = Accounts::start();
    let own_archive = accounts.fixture.seed_mailbox("Archive", None);
    accounts.fixture.edit(|account| {
        account
            .emails
            .get_mut(&accounts.uid)
            .expect("the seeded message")
            .mailbox_ids = Some(
            [
                (accounts.own_inbox.clone(), true),
                (own_archive.clone(), true),
            ]
            .into_iter()
            .collect(),
        );
    });
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/copy", HoldPoint::BeforeResponse);

    let moved = thread::scope(|scope| {
        let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
            .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
        let sync = accounts.fixture.sync();
        let (account_id, uid) = (&accounts.fixture.account_id, &accounts.uid);
        let moved = scope.spawn(move || sync.transfer_as(account_id, uid, &filing));
        hold.wait_until_held(Duration::from_secs(5));
        accounts.fixture.edit(|account| {
            account.emails.transaction(|txn| {
                let mut email = txn.get(&accounts.uid).expect("the original").clone();
                email
                    .mailbox_ids
                    .get_or_insert_default()
                    .remove(&own_archive);
                txn.update(&accounts.uid, email);
            });
        });
        hold.release();
        moved.join().unwrap()
    });

    let calls = accounts.calls();
    let arrived = moved.unwrap_or_else(|error| {
        panic!("the move left the message in the two accounts: {error}; calls: {calls:?}")
    });
    assert!(
        !accounts.own_has(&accounts.uid),
        "the move removes the original; calls: {calls:?}"
    );
    assert!(
        accounts.shared_email(&arrived).is_some(),
        "the copy is there"
    );
}

/// Another client changes a different message while the copy runs. The
/// destroy of the original meets a new state, reads again, and then moves.
#[test]
fn a_change_to_another_message_during_the_copy_still_destroys_the_original() {
    let accounts = Accounts::start();
    let other = accounts.fixture.edit(|account| {
        account.seed_email(EmailSeed::new(
            accounts.own_inbox.clone(),
            ("Carol", "carol@example.com"),
            "Other",
            "text",
            "2026-01-16T09:00:00Z",
        ))
    });
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/copy", HoldPoint::BeforeResponse);

    let arrived = thread::scope(|scope| {
        let moved = scope.spawn(|| accounts.move_to_shared());
        hold.wait_until_held(Duration::from_secs(5));
        accounts.fixture.edit(|account| {
            account.emails.transaction(|txn| {
                let mut email = txn.get(&other).expect("the other message").clone();
                email
                    .keywords
                    .get_or_insert_default()
                    .insert(keyword::FLAGGED.to_owned(), true);
                txn.update(&other, email);
            });
        });
        hold.release();
        moved.join().unwrap()
    });

    let calls = accounts.calls();
    assert_eq!(
        calls.iter().filter(|call| *call == "Email/get").count(),
        2,
        "the destroy met the new state and read again; calls: {calls:?}"
    );
    assert!(
        !accounts.own_has(&accounts.uid),
        "the move removes the original"
    );
    assert!(
        accounts.shared_email(&arrived).is_some(),
        "the copy is there"
    );
}

/// Another client changes the original after each read of the move. After
/// the third read the move gives an error and destroys nothing.
#[test]
fn an_original_that_changes_after_each_read_fails_the_move_and_stays() {
    let accounts = Accounts::start();
    let holds = [1, 2, 3].map(|_| {
        accounts
            .fixture
            .server
            .hold_next_method_at("Email/get", HoldPoint::BeforeResponse)
    });

    let moved = thread::scope(|scope| {
        let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
            .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
        let sync = accounts.fixture.sync();
        let (account_id, uid) = (&accounts.fixture.account_id, &accounts.uid);
        let moved = scope.spawn(move || sync.transfer_as(account_id, uid, &filing));
        for (count, hold) in holds.into_iter().enumerate() {
            hold.wait_until_held(Duration::from_secs(5));
            accounts.fixture.edit(|account| {
                account.emails.transaction(|txn| {
                    let mut email = txn.get(&accounts.uid).expect("the original").clone();
                    email
                        .keywords
                        .get_or_insert_default()
                        .insert(format!("$change{count}"), true);
                    txn.update(&accounts.uid, email);
                });
            });
            hold.release();
        }
        moved.join().unwrap()
    });

    let error = moved.expect_err("a move that sees a change after each read must fail");
    assert!(
        matches!(&error, SyncError::Client(client) if client.is_state_mismatch()),
        "{error:?}"
    );
    let left = accounts.fixture.edit(|account| {
        account
            .emails
            .get(&accounts.uid)
            .and_then(|email| email.mailbox_ids.clone())
    });
    assert_eq!(
        left.map(|ids| ids.into_keys().collect::<Vec<_>>()),
        Some(vec![accounts.own_inbox.clone()]),
        "a move that failed destroyed the original"
    );
}

/// The same as with `Email/copy`, on the path of a server that refuses it:
/// another client files the original into a second mailbox during the import.
#[test]
fn a_mailbox_another_client_adds_during_the_import_keeps_the_original() {
    let accounts = Accounts::started_with(
        MockServer::builder().refuse_email_copy("accountNotSupportedByMethod"),
    );
    let own_archive = accounts.fixture.seed_mailbox("Archive", None);
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/import", HoldPoint::BeforeResponse);

    thread::scope(|scope| {
        let moved = scope.spawn(|| accounts.move_to_shared());
        hold.wait_until_held(Duration::from_secs(5));
        accounts.fixture.edit(|account| {
            account.emails.transaction(|txn| {
                let mut email = txn.get(&accounts.uid).expect("the original").clone();
                email
                    .mailbox_ids
                    .get_or_insert_default()
                    .insert(own_archive.clone(), true);
                txn.update(&accounts.uid, email);
            });
        });
        hold.release();
        moved.join().unwrap();
    });

    let left = accounts.fixture.edit(|account| {
        account
            .emails
            .get(&accounts.uid)
            .and_then(|email| email.mailbox_ids.clone())
    });
    assert_eq!(
        left.map(|ids| ids.into_keys().collect::<Vec<_>>()),
        Some(vec![own_archive]),
        "the move destroyed a message that another client filed into Archive"
    );
}

/// A folder of a mail check asks the server during the import of a move. That
/// answer still names the original, so it must not serve the Inbox after the
/// move: the message would come back in the list.
#[test]
fn a_mail_check_during_the_import_does_not_bring_the_original_back() {
    let accounts = Accounts::started_with(
        MockServer::builder().refuse_email_copy("accountNotSupportedByMethod"),
    );
    let own_archive = accounts.fixture.seed_mailbox("Archive", None);
    let sync = accounts.fixture.sync();
    let account_id = &accounts.fixture.account_id;
    let (since, _) = sync.messages(&accounts.own_inbox).expect("a listing");
    accounts.fixture.edit(|account| {
        account.emails.transaction(|txn| {
            let mut email = txn.get(&accounts.uid).expect("the original").clone();
            email
                .keywords
                .get_or_insert_default()
                .insert(keyword::FLAGGED.to_owned(), true);
            txn.update(&accounts.uid, email);
        });
    });
    let check = MailCheck::new();
    let refresh = |mailbox: &Id| {
        sync.messages_since_into(account_id, mailbox, &since, 1, Some(&check), |row| row)
            .expect("a refresh")
    };
    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/import", HoldPoint::BeforeResponse);

    thread::scope(|scope| {
        let moved = scope.spawn(|| sync.transfer_as(account_id, &accounts.uid, &filing));
        hold.wait_until_held(Duration::from_secs(5));
        refresh(&own_archive);
        hold.release();
        moved.join().unwrap().expect("the message moves");
    });

    let MessageUpdate::Changed {
        present, absent, ..
    } = refresh(&accounts.own_inbox)
    else {
        panic!("the Inbox changed");
    };
    assert!(present.is_empty(), "the moved message is back: {present:?}");
    assert_eq!(absent, std::slice::from_ref(&accounts.uid));
}

/// The same as with `Email/copy`, on the path of a server that refuses it:
/// another client takes the original out of its second mailbox during the
/// import. The move reads again and destroys the original.
#[test]
fn an_original_another_client_takes_out_of_its_other_mailbox_during_the_import_is_destroyed() {
    let accounts = Accounts::started_with(
        MockServer::builder().refuse_email_copy("accountNotSupportedByMethod"),
    );
    let own_archive = accounts.fixture.seed_mailbox("Archive", None);
    accounts.fixture.edit(|account| {
        account
            .emails
            .get_mut(&accounts.uid)
            .expect("the seeded message")
            .mailbox_ids = Some(
            [
                (accounts.own_inbox.clone(), true),
                (own_archive.clone(), true),
            ]
            .into_iter()
            .collect(),
        );
    });
    let hold = accounts
        .fixture
        .server
        .hold_next_method_at("Email/import", HoldPoint::BeforeResponse);

    let moved = thread::scope(|scope| {
        let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
            .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
        let sync = accounts.fixture.sync();
        let (account_id, uid) = (&accounts.fixture.account_id, &accounts.uid);
        let moved = scope.spawn(move || sync.transfer_as(account_id, uid, &filing));
        hold.wait_until_held(Duration::from_secs(5));
        accounts.fixture.edit(|account| {
            account.emails.transaction(|txn| {
                let mut email = txn.get(&accounts.uid).expect("the original").clone();
                email
                    .mailbox_ids
                    .get_or_insert_default()
                    .remove(&own_archive);
                txn.update(&accounts.uid, email);
            });
        });
        hold.release();
        moved.join().unwrap()
    });

    let calls = accounts.calls();
    let arrived = moved.unwrap_or_else(|error| {
        panic!("the move left the message in the two accounts: {error}; calls: {calls:?}")
    });
    assert!(
        !accounts.own_has(&accounts.uid),
        "the move removes the original; calls: {calls:?}"
    );
    assert!(
        accounts.shared_email(&arrived).is_some(),
        "the copy is there"
    );
}

/// On the path of a server that refuses `Email/copy`: a refused update of an
/// original whose mailboxes did not change fails the move with that refusal,
/// and the original stays in its two mailboxes.
#[test]
fn a_refused_update_of_an_imported_original_in_two_mailboxes_fails_the_move() {
    let accounts = Accounts::started_with(
        MockServer::builder().refuse_email_copy("accountNotSupportedByMethod"),
    );
    let own_archive = accounts.fixture.seed_mailbox("Archive", None);
    let both = [
        (accounts.own_inbox.clone(), true),
        (own_archive.clone(), true),
    ];
    accounts.fixture.edit(|account| {
        account
            .emails
            .get_mut(&accounts.uid)
            .expect("the seeded message")
            .mailbox_ids = Some(both.iter().cloned().collect());
    });
    accounts
        .fixture
        .server
        .fail_next_email_set_update(accounts.uid.clone(), jmap_proto::error::set::FORBIDDEN);

    let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
        .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
    let error = accounts
        .fixture
        .sync()
        .transfer_as(&accounts.fixture.account_id, &accounts.uid, &filing)
        .expect_err("a forbidden update of the original must fail the move");

    let calls = accounts.calls();
    assert!(
        error
            .to_string()
            .contains(jmap_proto::error::set::FORBIDDEN),
        "the error is the refusal of the server, not {error}; calls: {calls:?}"
    );
    let left = accounts.fixture.edit(|account| {
        account
            .emails
            .get(&accounts.uid)
            .and_then(|email| email.mailbox_ids.clone())
    });
    assert_eq!(
        left,
        Some(both.into_iter().collect()),
        "the original is still in its two mailboxes; calls: {calls:?}"
    );
}

/// The same on the path of a server that refuses `Email/copy`. The first
/// read is that of the refused copy.
#[test]
fn an_imported_original_that_changes_after_each_read_fails_the_move_and_stays() {
    let accounts = Accounts::started_with(
        MockServer::builder().refuse_email_copy("accountNotSupportedByMethod"),
    );
    let holds = [1, 2, 3, 4].map(|_| {
        accounts
            .fixture
            .server
            .hold_next_method_at("Email/get", HoldPoint::BeforeResponse)
    });

    let moved = thread::scope(|scope| {
        let filing = Filing::moved(accounts.own_inbox.clone(), accounts.shared_archive.clone())
            .into_other_account(OtherAccount::Shared(accounts.shared.clone()));
        let sync = accounts.fixture.sync();
        let (account_id, uid) = (&accounts.fixture.account_id, &accounts.uid);
        let moved = scope.spawn(move || sync.transfer_as(account_id, uid, &filing));
        for (count, hold) in holds.into_iter().enumerate() {
            hold.wait_until_held(Duration::from_secs(5));
            accounts.fixture.edit(|account| {
                account.emails.transaction(|txn| {
                    let mut email = txn.get(&accounts.uid).expect("the original").clone();
                    email
                        .keywords
                        .get_or_insert_default()
                        .insert(format!("$change{count}"), true);
                    txn.update(&accounts.uid, email);
                });
            });
            hold.release();
        }
        moved.join().unwrap()
    });

    let error = moved.expect_err("a move that sees a change after each read must fail");
    assert!(
        matches!(&error, SyncError::Client(client) if client.is_state_mismatch()),
        "{error:?}"
    );
    let left = accounts.fixture.edit(|account| {
        account
            .emails
            .get(&accounts.uid)
            .and_then(|email| email.mailbox_ids.clone())
    });
    assert_eq!(
        left.map(|ids| ids.into_keys().collect::<Vec<_>>()),
        Some(vec![accounts.own_inbox.clone()]),
        "a move that failed destroyed the original"
    );
}
