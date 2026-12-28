// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A second try of a transfer between two accounts, after the connection
//! dropped in the first try.
//!
//! The server can copy the message and lose the answer. A second try must
//! then use that copy, and not make another one. It must also not take a
//! different message for the copy, because a move removes the original.

use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mail::store::JmapStore;
use jmap_mail_sync::{Filing, MailSync, OtherAccount};
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::error::method::{SERVER_UNAVAILABLE, UNKNOWN_METHOD, UNSUPPORTED_FILTER};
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

    fn set_keywords(&self, account: &Id, uid: &Id, keywords: &[&str]) {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(account).unwrap();
        account.emails.transaction(|emails| {
            let mut email = emails.get(uid).expect("the message").clone();
            let keywords = keywords.iter().map(|name| ((*name).to_owned(), true));
            email.keywords = Some(keywords.collect());
            emails.update(uid, email);
        });
    }

    fn keywords(&self, account: &Id, uid: &Id) -> Vec<String> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let email = state.account(account).unwrap().emails.get(uid).unwrap();
        email
            .keywords
            .clone()
            .unwrap_or_default()
            .into_keys()
            .collect()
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

/// The user sets a star between the two tries. The original has it, but it
/// goes away, so the copy must get it. A change of the copy stays. With
/// `$deleted`, an IMAP client would remove the only copy.
#[test]
fn a_star_set_between_the_two_tries_reaches_the_copy() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.moved();
    fixture.fail_first("Email/copy", Fault::DropResponse, &filing);
    let copy = fixture.ids(&fixture.shared).remove(0);
    fixture.set_keywords(
        &fixture.own,
        &fixture.uid,
        &["$deleted", "$flagged", "$junk"],
    );
    fixture.set_keywords(&fixture.shared, &copy, &["$seen", "$notjunk"]);

    fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_eq!(fixture.ids(&fixture.shared), std::slice::from_ref(&copy));
    assert_eq!(
        fixture.keywords(&fixture.shared, &copy),
        ["$flagged", "$junk", "$seen"]
    );
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

/// The other account refuses the star for good. The move goes on.
#[test]
fn a_star_that_the_copy_cannot_have_does_not_stop_the_move() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.moved();
    fixture.fail_first("Email/copy", Fault::DropResponse, &filing);
    let copy = fixture.ids(&fixture.shared).remove(0);
    fixture.set_keywords(&fixture.own, &fixture.uid, &["$flagged"]);
    fixture
        .server
        .fail_next_email_set_update(copy.clone(), "forbidden");

    fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_eq!(fixture.ids(&fixture.shared), [copy]);
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

/// The copy goes away before it gets the star. The original is then the only
/// one, so it must not go without a new copy.
#[test]
fn a_copy_that_goes_away_during_the_second_try_is_made_again() {
    let fixture = Fixture::start(MockServer::builder());
    let filing = fixture.moved();
    fixture.fail_first("Email/copy", Fault::DropResponse, &filing);
    let copy = fixture.ids(&fixture.shared).remove(0);
    fixture.set_keywords(&fixture.own, &fixture.uid, &["$flagged"]);
    fixture
        .server
        .fail_next_email_set_update(copy.clone(), "notFound");

    let arrived = fixture
        .store
        .transfer_between_accounts(&fixture.uid, None, &filing)
        .expect("the second try");

    assert_ne!(arrived, copy);
    assert_eq!(fixture.keywords(&fixture.shared, &arrived), ["$flagged"]);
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

/// An IMAP client marks a message with `$deleted` and removes it later. The
/// original must not go because of such a copy.
#[test]
fn a_copy_that_is_marked_as_deleted_is_not_the_copy() {
    let fixture = Fixture::start(MockServer::builder());
    let marked = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.account_mut(&fixture.shared).unwrap();
        sharer.seed_email(seed(&fixture.archive, "first").keyword("$deleted"))
    };

    let arrived = fixture
        .store
        .replay_transfer_between_accounts(&fixture.uid, None, &fixture.moved())
        .expect("the replay");

    assert_ne!(arrived, marked);
    assert_eq!(fixture.ids(&fixture.shared).len(), 2);
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

/// Changes one kind of answer of the server.
struct Altered {
    inner: UreqTransport,
    /// Refuse `Email/query` with this method error.
    refused_query: Option<&'static str>,
    /// Keep only this number of bytes of each download.
    kept_bytes: Option<usize>,
}

impl Transport for Altered {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body = String::from_utf8_lossy(request.body.unwrap_or_default()).into_owned();
        let downloads = request.url.contains("/download/");
        let mut response = self.inner.execute(request)?;
        if let Some(kept) = self.kept_bytes.filter(|_| downloads) {
            response.body.truncate(kept);
        }
        let Some(refusal) = self.refused_query.filter(|_| body.contains("Email/query")) else {
            return Ok(response);
        };
        let mut answer: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        for call in answer["methodResponses"].as_array_mut().unwrap() {
            // RFC 8620 3.7: a reference to a failed call fails too.
            let error = match call[0] == "Email/query" {
                true => refusal,
                false => "invalidResultReference",
            };
            call[0] = "error".into();
            call[1] = serde_json::json!({ "type": error });
        }
        response.body = serde_json::to_vec(&answer).unwrap();
        Ok(response)
    }
}

fn altered(
    fixture: &Fixture,
    refused_query: Option<&'static str>,
    kept_bytes: Option<usize>,
) -> Box<JmapStore> {
    let client = Client::builder()
        .transport(Altered {
            inner: UreqTransport::default(),
            refused_query,
            kept_bytes,
        })
        .connect(fixture.server.origin(), Credentials::none())
        .expect("connected");
    let store = JmapStore::detached();
    store.store_connection(MailSync::new(client, fixture.own.clone()));
    store
}

/// Else a move that waited offline never goes out on such a server.
#[test]
fn a_server_that_refuses_the_search_still_gets_the_move() {
    let fixture = Fixture::start(MockServer::builder());
    altered(&fixture, Some(UNSUPPORTED_FILTER), None)
        .replay_transfer_between_accounts(&fixture.uid, None, &fixture.moved())
        .expect("the replay");

    assert_eq!(fixture.ids(&fixture.shared).len(), 1);
    assert!(fixture.ids(&fixture.own).is_empty(), "the original goes");
}

/// A later try can search, so this one makes no copy that can be the second.
#[test]
fn a_search_that_fails_for_now_changes_nothing() {
    let fixture = Fixture::start(MockServer::builder());
    altered(&fixture, Some(SERVER_UNAVAILABLE), None)
        .replay_transfer_between_accounts(&fixture.uid, None, &fixture.moved())
        .expect_err("the search fails");

    assert!(fixture.ids(&fixture.shared).is_empty());
    assert_eq!(fixture.ids(&fixture.own).len(), 1);
}

/// The two texts differ only after the bytes that arrive.
#[test]
fn a_download_that_is_too_short_proves_no_copy() {
    let fixture = Fixture::start(MockServer::builder());
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.account_mut(&fixture.shared).unwrap();
        sharer.seed_email(seed(&fixture.archive, "other"));
    }
    altered(&fixture, None, Some(20))
        .replay_transfer_between_accounts(&fixture.uid, None, &fixture.moved())
        .expect("the replay");

    assert_eq!(fixture.ids(&fixture.shared).len(), 2, "both texts stay");
}
