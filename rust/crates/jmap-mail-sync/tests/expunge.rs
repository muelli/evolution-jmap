// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The permanent removal of a message from one mailbox: the write behind
//! `expunge_sync` in Camel.
//!
//! This write has two requests. `camel_folder_expunge_sync` tells a *folder*
//! to remove the messages that the user marked as deleted *in that folder*. In
//! IMAP, a message is in exactly one mailbox, so this is clear. In JMAP, RFC
//! 8621 §4.6 makes `mailboxIds` a set, so one message can be in the inbox and
//! in a folder of the user. The two possible writes have different results:
//!
//! - `Email/set` **destroy** removes the message from the account. This is
//!   correct when this mailbox is the last one. Otherwise, it deletes data: an
//!   empty trash also removes the copy in "Work".
//! - `Email/set` **update** with `mailboxIds/<this>: null` removes the message
//!   from this mailbox only. This is correct for the second case. For the
//!   first case, a server that keeps the RFC 8621 §4.6 invariant refuses it,
//!   because the message then has no mailbox.
//!
//! Camel cannot know which case applies: a summary row records only the
//! mailbox of its listing. Thus the code reads the mailboxes first, then
//! selects the write from the answer. These tests examine that sequence.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mail_sync::{Filing, MailSync, SyncError, Wanted};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use serde_json::json;

mod common;
use common::Fixture;

/// Forwards each request to a real transport. After the server answers a
/// request that names `Email/get`, it calls `after` with the count of earlier such answers.
struct AfterEachEmailGet {
    inner: UreqTransport,
    reads: Arc<AtomicUsize>,
    after: Box<dyn Fn(usize) + Send + Sync>,
}

impl Transport for AfterEachEmailGet {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let is_read = request
            .body
            .is_some_and(|body| String::from_utf8_lossy(body).contains("Email/get"));
        let response = self.inner.execute(request)?;
        if is_read {
            (self.after)(self.reads.fetch_add(1, Ordering::SeqCst));
        }
        Ok(response)
    }
}

impl Fixture {
    /// A sync whose client calls `after` after each answer to `Email/get`, as
    /// another client that writes between the read and the next request.
    /// The returned counter gives the number of reads.
    fn sync_after_each_read(
        &self,
        after: impl Fn(&Client, usize) + Send + Sync + 'static,
    ) -> (MailSync, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let origin = self.server.origin().to_owned();
        let client = Client::builder()
            .transport(AfterEachEmailGet {
                inner: UreqTransport::default(),
                reads: Arc::clone(&reads),
                after: Box::new(move |n| {
                    after(&Client::connect(&origin, Credentials::none()).unwrap(), n)
                }),
            })
            .connect(self.server.origin(), Credentials::none())
            .unwrap();
        (MailSync::new(client, self.account_id.clone()), reads)
    }

    fn seed_message(&self, mailbox: &Id) -> Id {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        account.seed_email(EmailSeed::new(
            mailbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ))
    }

    /// Whether the account still has the message.
    fn holds(&self, uid: &Id) -> bool {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&self.account_id)
            .unwrap()
            .emails
            .get(uid)
            .is_some()
    }

    /// The mailboxes of the message on the server now.
    fn mailboxes_on_server(&self, uid: &Id) -> BTreeMap<Id, bool> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.account_id).unwrap();
        account
            .emails
            .get(uid)
            .expect("the seeded message")
            .mailbox_ids
            .clone()
            .unwrap_or_default()
    }

    /// Overwrite the `mailboxIds` of a seeded message in the store. This makes
    /// states that a conforming server never sends (RFC 8621 §4.6 makes each
    /// present value `true`).
    fn set_mailbox_ids(&self, uid: &Id, mailbox_ids: BTreeMap<Id, bool>) {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        account
            .emails
            .get_mut(uid)
            .expect("the seeded message")
            .mailbox_ids = Some(mailbox_ids);
    }
}

#[test]
fn a_message_this_mailbox_is_the_last_home_of_is_destroyed() {
    // The usual case, as in "empty the trash": the message is only in this
    // mailbox. Removal from the mailbox and destruction then have the same
    // result, but RFC 8621 §4.6 permits only destruction.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let uid = fixture.seed_message(&inbox);

    fixture
        .sync()
        .expunge_message(&uid, &inbox)
        .expect("the message to be expunged");

    assert!(
        !fixture.holds(&uid),
        "the account should no longer hold a message its last mailbox expunged"
    );
}

#[test]
fn a_message_filed_elsewhere_too_only_leaves_this_mailbox() {
    // This case is the reason for the read. The user copied the message to a
    // folder, then deleted it from the inbox. Destruction also removes the copy.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let uid = fixture.seed_message(&inbox);
    let sync = fixture.sync();
    sync.file_message(&uid, &Filing::copied_into(archive.clone()))
        .expect("the copy to be filed");

    sync.expunge_message(&uid, &inbox)
        .expect("the message to be expunged");

    assert!(
        fixture.holds(&uid),
        "a message the user also filed elsewhere must survive an expunge here"
    );
    assert_eq!(
        fixture.mailboxes_on_server(&uid).keys().collect::<Vec<_>>(),
        vec![&archive],
        "the expunged mailbox should be the only member the write removed"
    );
}

#[test]
fn a_message_that_is_not_in_this_mailbox_is_left_exactly_as_it_is() {
    // A summary row records the last listing. A different client can move the
    // message while Evolution has the folder open. Then the message is already
    // out of this mailbox, so the expunge does nothing. A destruction based on
    // an old row deletes mail.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let uid = fixture.seed_message(&archive);

    fixture
        .sync()
        .expunge_message(&uid, &inbox)
        .expect("an expunge of a mailbox the message is not in to be no work");

    let calls = fixture.server.method_calls();
    assert!(!calls.iter().any(|call| call == "Email/set"), "{calls:?}");
    assert!(fixture.holds(&uid), "the message must survive untouched");
    assert_eq!(
        fixture.mailboxes_on_server(&uid).keys().collect::<Vec<_>>(),
        vec![&archive],
        "nothing about where the message is filed should have changed"
    );
}

#[test]
fn a_message_another_client_destroyed_is_reported_as_gone_rather_than_failed() {
    // All writes in this crate apply the same rule: a uid comes from the last
    // listing. If a different client destroyed the message, the expunge has
    // no work, and it is not an error.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);

    let error = fixture
        .sync()
        .expunge_message(&Id::new("nosuchmessage"), &inbox)
        .expect_err("a message the account does not have");

    match error {
        SyncError::NoSuchMessage(uid) => assert_eq!(uid.as_str(), "nosuchmessage"),
        other => panic!("expected NoSuchMessage, got {other:?}"),
    }
}

#[test]
fn expunging_the_same_message_twice_reports_the_second_as_gone() {
    // The same expunge again, as in a retry after a partial failure. Thus the
    // caller can remove the row on NoSuchMessage and show no error.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let uid = fixture.seed_message(&inbox);
    let sync = fixture.sync();
    sync.expunge_message(&uid, &inbox).expect("the first");

    let error = sync
        .expunge_message(&uid, &inbox)
        .expect_err("the message is not there to expunge twice");

    match error {
        SyncError::NoSuchMessage(gone) => assert_eq!(gone, uid),
        other => panic!("expected NoSuchMessage, got {other:?}"),
    }
}

#[test]
fn a_false_valued_mailbox_entry_is_refused_rather_than_guessed_at() {
    // RFC 8621 §4.6 makes each present `mailboxIds` value `true`. A `false`
    // value violates the RFC, and neither write is safe:
    // - As membership, the entry turns a message in one mailbox into an update
    //   that leaves it in no mailbox, which a conforming server refuses.
    // - Ignored, the entry can cause destruction of a copy.
    // Thus the code refuses it at the start, as `sender_for` refuses an
    // identity without an id.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let uid = fixture.seed_message(&inbox);
    fixture.set_mailbox_ids(
        &uid,
        BTreeMap::from([(inbox.clone(), true), (archive, false)]),
    );

    let error = fixture
        .sync()
        .expunge_message(&uid, &inbox)
        .expect_err("a false-valued mailboxIds entry must not be guessed at");

    match error {
        SyncError::Client(jmap_client::Error::Protocol(message)) => {
            assert!(
                message.contains("false-valued"),
                "expected a message naming the false-valued entry, got: {message}"
            );
        }
        other => panic!("expected a protocol error, got {other:?}"),
    }
    assert!(
        fixture.holds(&uid),
        "a refused expunge must leave the message untouched"
    );
}

#[test]
fn a_message_trashed_from_its_last_mailbox_moves_into_the_trash() {
    // A delete outside the trash keeps the message. The trash is the place
    // where the user and every other client look for it.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let trash = fixture.seed_mailbox("Trash", None);
    let uid = fixture.seed_message(&inbox);

    fixture
        .sync()
        .trash_message(&uid, &inbox, &trash)
        .expect("the message to be trashed");

    assert_eq!(
        fixture.mailboxes_on_server(&uid).keys().collect::<Vec<_>>(),
        vec![&trash],
        "the message should be in the trash and nowhere else"
    );
}

#[test]
fn a_message_trashed_from_one_of_two_mailboxes_only_leaves_that_mailbox() {
    // The copy in the other mailbox stays. The trash does not get it, because
    // the message is not deleted: only one of its places is gone.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let trash = fixture.seed_mailbox("Trash", None);
    let uid = fixture.seed_message(&inbox);
    let sync = fixture.sync();
    sync.file_message(&uid, &Filing::copied_into(archive.clone()))
        .expect("the copy to be filed");

    sync.trash_message(&uid, &inbox, &trash)
        .expect("the message to be trashed");

    assert_eq!(
        fixture.mailboxes_on_server(&uid).keys().collect::<Vec<_>>(),
        vec![&archive],
    );
}

#[test]
fn a_message_trashed_from_a_mailbox_it_is_not_in_is_left_as_it_is() {
    // A different client moved the message after the last listing. A move
    // based on the old row would take it from where the user put it.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let trash = fixture.seed_mailbox("Trash", None);
    let uid = fixture.seed_message(&archive);

    fixture
        .sync()
        .trash_message(&uid, &inbox, &trash)
        .expect("nothing to do is not a failure");

    assert_eq!(
        fixture.mailboxes_on_server(&uid).keys().collect::<Vec<_>>(),
        vec![&archive],
    );
}

#[test]
fn a_message_trashed_that_the_account_does_not_hold_is_no_such_message() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let trash = fixture.seed_mailbox("Trash", None);

    let outcome = fixture
        .sync()
        .trash_message(&Id::new("nosuchmessage"), &inbox, &trash);

    assert!(matches!(outcome, Err(SyncError::NoSuchMessage(_))));
}

/// ROADMAP item 179(d): `Email/get` and `Email/set` are method calls under
/// one `accountId`, so expunging a message of a shared account must carry
/// that account, not the sync's own one. `expunge_message_as` is the entry
/// point a caller that resolved the owning account
/// (`FolderTree::owning_account`) uses instead of `expunge_message`.
#[test]
fn expunge_message_as_destroys_in_the_named_account_not_the_syncs_own() {
    let fixture = Fixture::start();

    let shared = Id::new("A2");
    let (shared_inbox, shared_uid) = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        let inbox = sharer.seed_mailbox("Inbox", None);
        let uid = sharer.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (inbox, uid)
    };

    fixture
        .sync()
        .expunge_message_as(&shared, &shared_uid, &shared_inbox)
        .expect("the expunge writes into the named account");

    let state = fixture.server.state();
    let state = state.lock().unwrap();
    assert!(
        !state.account(&shared).unwrap().emails.contains(&shared_uid),
        "the message must be destroyed in the named shared account"
    );
}

/// ROADMAP item 179(d): `Email/get` and `Email/set` are method calls under
/// one `accountId`, so trashing a message of a shared account must carry
/// that account, not the sync's own one. `trash_message_as` is the entry
/// point a caller that resolved the owning account
/// (`FolderTree::owning_account`) uses instead of `trash_message`.
#[test]
fn trash_message_as_moves_into_the_named_accounts_own_trash() {
    let fixture = Fixture::start();

    let shared = Id::new("A2");
    let (shared_inbox, shared_trash, shared_uid) = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        let inbox = sharer.seed_mailbox("Inbox", None);
        let trash = sharer.seed_mailbox("Trash", None);
        let uid = sharer.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (inbox, trash, uid)
    };

    fixture
        .sync()
        .trash_message_as(&shared, &shared_uid, &shared_inbox, &shared_trash)
        .expect("the trash writes into the named account");

    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let mailboxes = state
        .account(&shared)
        .unwrap()
        .emails
        .get(&shared_uid)
        .unwrap()
        .mailbox_ids
        .clone()
        .unwrap_or_default();
    assert_eq!(
        mailboxes.keys().collect::<Vec<_>>(),
        vec![&shared_trash],
        "the message must move into the named shared account's own trash"
    );
}

/// Another client files the message into a second mailbox after the expunge
/// read it. The destroy must not delete the message in that mailbox too.
#[test]
fn a_message_another_client_files_elsewhere_during_the_expunge_stays_there() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let uid = fixture.seed_message(&inbox);
    let (account, message, into) = (fixture.account_id.clone(), uid.clone(), archive.clone());
    let (sync, _) = fixture.sync_after_each_read(move |other, n| {
        if n == 0 {
            other
                .email_update(
                    &account,
                    &message,
                    json!({ format!("mailboxIds/{into}"): true }),
                )
                .unwrap();
        }
    });

    sync.expunge_message(&uid, &inbox)
        .expect("the message to leave the inbox");

    assert!(fixture.holds(&uid), "the expunge destroyed the message");
    assert_eq!(
        fixture.mailboxes_on_server(&uid),
        BTreeMap::from([(archive, true)]),
        "the expunge of the inbox destroyed the message in the other mailbox"
    );
}

/// A change to a different message after the first read makes the first
/// destroy fail with `stateMismatch`. The expunge reads again and destroys.
#[test]
fn a_change_to_another_message_during_the_expunge_reads_again_and_destroys() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let uid = fixture.seed_message(&inbox);
    let other_message = fixture.seed_message(&inbox);
    let account = fixture.account_id.clone();
    let (sync, reads) = fixture.sync_after_each_read(move |other, n| {
        if n == 0 {
            other
                .email_update(&account, &other_message, json!({ "keywords/$seen": true }))
                .unwrap();
        }
    });

    sync.expunge_message(&uid, &inbox)
        .expect("the message to be expunged");

    assert!(!fixture.holds(&uid), "the message is still on the server");
    assert_eq!(reads.load(Ordering::SeqCst), 2, "one read, then one more");
}

/// Another client changes a message after each read of the expunge. Each
/// destroy fails with `stateMismatch`. The expunge gives an error and keeps the message.
#[test]
fn a_message_whose_account_changes_after_each_read_is_kept_with_an_error() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let uid = fixture.seed_message(&inbox);
    let other_message = fixture.seed_message(&inbox);
    let account = fixture.account_id.clone();
    let (sync, reads) = fixture.sync_after_each_read(move |other, n| {
        let seen = n % 2 == 0;
        other
            .email_update(
                &account,
                &other_message,
                json!({ "keywords/$seen": seen.then_some(true) }),
            )
            .unwrap();
    });

    let outcome = sync.expunge_message(&uid, &inbox);

    assert!(
        matches!(&outcome, Err(SyncError::Client(error)) if error.is_state_mismatch()),
        "expected a state mismatch, got {outcome:?}"
    );
    assert!(fixture.holds(&uid), "the message was destroyed");
    assert_eq!(
        reads.load(Ordering::SeqCst),
        3,
        "the expunge reads three times"
    );
}

/// The state of one read protects the destroys of one request. Thus a request
/// has no more messages than one `Email/get` can read.
#[test]
fn a_request_has_no_more_messages_than_one_read_allows() {
    let server = MockServer::builder().objects_in_get(2).start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let sync = MailSync::new(client, server.account_id());

    assert_eq!(sync.changes_per_request(), 2);
}

/// The answer to one `Email/get` can come in parts. Another client files the
/// first message into a second mailbox before the second part. The destroy
/// must use the state of the first part.
#[test]
fn a_message_filed_elsewhere_between_two_parts_of_the_read_stays_there() {
    let fixture = Fixture::started_with(MockServer::builder().objects_in_get(1));
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let uids = [fixture.seed_message(&inbox), fixture.seed_message(&inbox)];
    let (account, message, into) = (fixture.account_id.clone(), uids[0].clone(), archive.clone());
    let (sync, _) = fixture.sync_after_each_read(move |other, n| {
        if n == 0 {
            other
                .email_update(
                    &account,
                    &message,
                    json!({ format!("mailboxIds/{into}"): true }),
                )
                .unwrap();
        }
    });

    sync.remove_messages_as(&fixture.account_id, &uids, &inbox, None, |_| Wanted::Yes)
        .expect("the messages to leave the inbox");

    assert!(
        fixture.holds(&uids[0]),
        "the expunge destroyed the message in the other mailbox"
    );
    assert!(!fixture.holds(&uids[1]));
}

/// With [`Wanted::IfElsewhere`], a message leaves the mailbox only if another one has it.
#[test]
fn a_removal_only_if_elsewhere_destroys_nothing() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", None);
    let archive = fixture.seed_mailbox("Archive", None);
    let uids = [fixture.seed_message(&inbox), fixture.seed_message(&inbox)];
    let sync = fixture.sync();
    sync.file_message(&uids[1], &Filing::copied_into(archive.clone()))
        .unwrap();

    let outcomes = sync
        .remove_messages_as(&fixture.account_id, &uids, &inbox, None, |_| {
            Wanted::IfElsewhere
        })
        .unwrap();

    assert!(matches!(outcomes[..], [None, Some(Ok(()))]));
    assert_eq!(
        fixture.mailboxes_on_server(&uids[0]),
        BTreeMap::from([(inbox, true)])
    );
    assert_eq!(
        fixture.mailboxes_on_server(&uids[1]),
        BTreeMap::from([(archive, true)])
    );
}
