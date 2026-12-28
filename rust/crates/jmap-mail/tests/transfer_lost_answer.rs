// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A second try of a transfer between two accounts, after the connection
//! dropped in the first try.
//!
//! The server can copy the message and lose the answer. A second try must
//! then use that copy, and not make another one. It must also not take a
//! different message for the copy, because a move removes the original.

use jmap_client::{Client, Credentials};
use jmap_mail::store::JmapStore;
use jmap_mail_sync::{Filing, MailSync, OtherAccount};
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::error::method::UNKNOWN_METHOD;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultHandle, FaultTransport};

const RECEIVED: &str = "2026-01-15T09:00:00Z";

/// A message whose size does not depend on `word`, if `word` has 5 letters.
fn raw(word: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.com>\r\n\
         To: Bob <bob@example.com>\r\n\
         Subject: Plan\r\n\
         Message-ID: <plan@example.com>\r\n\
         \r\n\
         {word}\r\n"
    )
    .into_bytes()
}

fn seed(mailbox: &Id, word: &str) -> EmailSeed {
    EmailSeed::new(
        mailbox.clone(),
        ("Alice", "alice@example.com"),
        "Plan",
        word,
        RECEIVED,
    )
    .raw_source(raw(word))
}

struct Fixture {
    server: MockServer,
    store: Box<JmapStore>,
    faults: FaultHandle,
    own: Id,
    shared: Id,
    inbox: Id,
    archive: Id,
    uid: Id,
}

impl Fixture {
    fn start(builder: MockServerBuilder) -> Self {
        let server = builder.start();
        let own = server.account_id();
        let shared = Id::new("shared-owner");
        let (inbox, archive, uid) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&own).unwrap();
            let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
            let uid = account.seed_email(seed(&inbox, "first"));
            let sharer = state.add_account(shared.clone(), "Bob");
            sharer.is_personal = false;
            let archive = sharer.seed_mailbox("Archive", None);
            (inbox, archive, uid)
        };
        let (store, faults) = connected(&server, &own);
        Self {
            server,
            store,
            faults,
            own,
            shared,
            inbox,
            archive,
            uid,
        }
    }

    fn moved(&self) -> Filing {
        Filing::moved(self.inbox.clone(), self.archive.clone())
            .into_other_account(OtherAccount::Shared(self.shared.clone()))
    }

    fn copied(&self) -> Filing {
        Filing::copied_into(self.archive.clone())
            .into_other_account(OtherAccount::Shared(self.shared.clone()))
    }

    /// The ids in the account `account`.
    fn ids(&self, account: &Id) -> Vec<Id> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let emails = &state.account(account).unwrap().emails;
        emails.iter().map(|(id, _)| id.clone()).collect()
    }

    /// Runs `filing` with `fault` on the next `method`. The first try fails.
    fn fail_first(&self, method: &str, fault: Fault, filing: &Filing) {
        self.faults.on_next(method, fault);
        self.store
            .transfer_between_accounts(&self.uid, None, filing)
            .expect_err("the fault ends the first try");
    }
}

fn connected(server: &MockServer, own: &Id) -> (Box<JmapStore>, FaultHandle) {
    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    let store = JmapStore::detached();
    store.store_connection(MailSync::new(client, own.clone()));
    (store, faults)
}

#[test]
fn a_move_whose_copy_got_no_answer_makes_no_second_copy() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.moved();
    fixture.fail_first("Email/copy", Fault::DropResponse, &filing);
    let copies = fixture.ids(&fixture.shared);
    assert_eq!(copies.len(), 1, "the server made the copy");

    let arrived = fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_eq!(fixture.ids(&fixture.shared), copies);
    assert_eq!(arrived, copies[0], "the id of the copy that is there");
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

#[test]
fn a_copy_that_got_no_answer_is_not_made_again() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.copied();
    fixture.fail_first("Email/copy", Fault::DropResponse, &filing);

    fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_eq!(fixture.ids(&fixture.shared).len(), 1);
    assert_eq!(
        fixture.ids(&fixture.own),
        std::slice::from_ref(&fixture.uid)
    );
}

/// The path of a server without `Email/copy`.
#[test]
fn a_move_whose_import_got_no_answer_makes_no_second_copy() {
    let fixture = Fixture::start(MockServer::builder().refuse_email_copy(UNKNOWN_METHOD));
    let filing = fixture.moved();
    fixture.fail_first("Email/import", Fault::DropResponse, &filing);
    assert_eq!(fixture.ids(&fixture.shared).len(), 1, "the import ran");

    fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_eq!(fixture.ids(&fixture.shared).len(), 1);
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

#[test]
fn a_move_that_failed_after_the_copy_only_removes_the_original() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.moved();
    fixture.fail_first("Email/set", Fault::DropRequest, &filing);
    assert_eq!(fixture.ids(&fixture.own).len(), 1, "the original is there");

    fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_eq!(fixture.ids(&fixture.shared).len(), 1);
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

/// Two versions of a draft can have the same size, date and `Message-ID`. A
/// move that takes one for the other destroys the only copy of a text.
#[test]
fn a_different_message_of_the_same_size_and_id_is_not_the_copy() {
    let fixture = Fixture::start(MockServer::builder());
    let other = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.account_mut(&fixture.shared).unwrap();
        sharer.seed_email(seed(&fixture.archive, "other"))
    };
    let filing = fixture.moved();
    fixture.fail_first("Email/copy", Fault::DropRequest, &filing);

    let arrived = fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_ne!(arrived, other);
    assert_eq!(fixture.ids(&fixture.shared).len(), 2, "both texts stay");
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

/// The filing is on disk, so another process can send it again.
#[test]
fn a_replay_after_a_restart_makes_no_second_copy() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.moved();
    fixture.fail_first("Email/copy", Fault::DropResponse, &filing);

    let (restarted, _faults) = connected(&fixture.server, &fixture.own);
    restarted
        .replay_transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the replay");

    assert_eq!(fixture.ids(&fixture.shared).len(), 1);
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

/// The user can ask for two copies. Only a try with no answer looks for one.
#[test]
fn a_second_copy_after_a_success_is_a_new_copy() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.copied();
    fixture.fail_first("Email/copy", Fault::DropRequest, &filing);
    for copies in 1..=2 {
        fixture
            .store
            .transfer_between_accounts(&fixture.uid, None, &filing)
            .expect("the copy");
        assert_eq!(fixture.ids(&fixture.shared).len(), copies);
    }
}
