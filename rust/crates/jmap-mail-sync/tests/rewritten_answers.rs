// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Answers that the mock server does not give by itself: a failure that is not
//! `cannotCalculateChanges`, and races where a different client destroys a
//! message between two calls of this client.
//!
//! The mock keeps its store consistent, so the tests rewrite its real
//! responses on the way to the client. Each test rewrites the answer of one
//! method and does not change other calls.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mail_sync::{Filing, MailSync, MessageUpdate, OtherAccount, SyncError};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;
use serde_json::{Value, json};

mod common;
use common::Fixture;

type Rewrite = Arc<dyn Fn(&mut Value) + Send + Sync>;

/// The real transport, which applies `rewrite` to each JSON response body: the
/// session document and each API response.
struct Rewriting {
    inner: UreqTransport,
    rewrite: Rewrite,
}

impl Transport for Rewriting {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let mut response = self.inner.execute(request)?;
        if let Ok(mut body) = serde_json::from_slice::<Value>(&response.body) {
            (self.rewrite)(&mut body);
            response.body = serde_json::to_vec(&body).expect("JSON serialises");
        }
        Ok(response)
    }
}

impl Fixture {
    /// A sync with a client that gets each answer to `method` (the invocation
    /// `[name, arguments, callId]`) through `rewrite`.
    fn sync_rewriting(
        &self,
        method: &'static str,
        rewrite: impl Fn(&mut Value) + Send + Sync + 'static,
    ) -> MailSync {
        self.sync_rewriting_bodies(move |body: &mut Value| {
            let invocations = body
                .get_mut("methodResponses")
                .and_then(Value::as_array_mut);
            for invocation in invocations.into_iter().flatten() {
                if invocation[0] == method {
                    rewrite(invocation);
                }
            }
        })
    }

    /// A sync with a client that gets each JSON body through `rewrite`.
    fn sync_rewriting_bodies(
        &self,
        rewrite: impl Fn(&mut Value) + Send + Sync + 'static,
    ) -> MailSync {
        let rewrite: Rewrite = Arc::new(rewrite);
        let client = Client::builder()
            .transport(Rewriting {
                inner: UreqTransport::new(Duration::from_secs(10)),
                rewrite,
            })
            .connect(self.server.origin(), Credentials::none())
            .unwrap();
        MailSync::new(client, self.account_id.clone())
    }

    fn message(mailbox: &Id, subject: &str) -> EmailSeed {
        EmailSeed::new(
            mailbox.clone(),
            ("Bob", "bob@example.com"),
            subject,
            "text",
            "2026-01-15T09:00:00Z",
        )
    }

    /// Seed a message that is older than each state that a test uses.
    fn seed(&self, mailbox: &Id, subject: &str) -> Id {
        self.edit(|account| account.seed_email(Self::message(mailbox, subject)))
    }

    /// Deliver a message as a state change that `Email/changes` reports.
    fn deliver(&self, mailbox: &Id, subject: &str) -> Id {
        self.edit(|account| account.deliver_email(Self::message(mailbox, subject)))
    }
}

/// Replace a method response with a method-level error of `kind`.
fn method_error(kind: &'static str) -> impl Fn(&mut Value) + Send + Sync {
    move |invocation: &mut Value| {
        let call_id = invocation[2].clone();
        *invocation = json!(["error", { "type": kind }, call_id]);
    }
}

/// Change each `destroyed` id of an `Email/set` answer into a `notDestroyed`
/// entry of `kind`.
fn not_destroyed(kind: &'static str) -> impl Fn(&mut Value) + Send + Sync {
    move |invocation: &mut Value| {
        let arguments = &mut invocation[1];
        let destroyed = arguments["destroyed"].take();
        let refused: serde_json::Map<String, Value> = destroyed
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|id| (id.to_string(), json!({ "type": kind })))
            .collect();
        arguments["destroyed"] = json!([]);
        arguments["notDestroyed"] = Value::Object(refused);
    }
}

/// Only `cannotCalculateChanges` and an unknown state cause a new folder
/// listing. Other `Mailbox/changes` failures are errors, and a rebuilt tree
/// hides them.
#[test]
fn an_ordinary_failure_of_mailbox_changes_is_reported_not_rebuilt_over() {
    let fixture = Fixture::start();
    fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    let (state, _) = fixture.sync().folder_tree().unwrap();

    let result = fixture
        .sync_rewriting("Mailbox/changes", method_error("serverFail"))
        .folder_tree_since(&state);

    assert!(
        matches!(result, Err(SyncError::Client(_))),
        "a serverFail must fail the refresh, got {result:?}"
    );
}

/// The same rule for the messages of a mailbox: an `Email/changes` failure
/// that is not about the state makes the refresh fail. It does not cause a
/// new listing.
#[test]
fn an_ordinary_failure_of_email_changes_is_reported_not_relisted_over() {
    let fixture = Fixture::start();
    let inbox = fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    fixture.seed(&inbox, "Old");
    let (state, held) = fixture.sync().messages(&inbox).unwrap();

    let result = fixture
        .sync_rewriting("Email/changes", method_error("serverFail"))
        .messages_since(&inbox, &state, held.len());

    assert!(
        matches!(result, Err(SyncError::Client(_))),
        "a serverFail must fail the refresh, got {result:?}"
    );
}

/// The delta names a message, but the next `Email/get` does not return it:
/// the message was destroyed between the two calls. The folder can have a row
/// for it, so the result must report it as absent, not omit it.
#[test]
fn a_message_destroyed_between_the_delta_and_its_fetch_is_reported_absent() {
    let fixture = Fixture::start();
    let inbox = fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    fixture.seed(&inbox, "Old");
    let (state, held) = fixture.sync().messages(&inbox).unwrap();
    let vanished = fixture.deliver(&inbox, "Gone before it was fetched");

    let update = fixture
        .sync_rewriting("Email/get", |invocation| {
            let arguments = &mut invocation[1];
            let listed = arguments["list"].take();
            let ids: Vec<Value> = listed
                .as_array()
                .into_iter()
                .flatten()
                .map(|email| email["id"].clone())
                .collect();
            arguments["list"] = json!([]);
            arguments["notFound"] = Value::Array(ids);
        })
        .messages_since(&inbox, &state, held.len())
        .unwrap();

    match update {
        MessageUpdate::Changed {
            present, absent, ..
        } => {
            assert!(present.is_empty(), "nothing was fetched: {present:?}");
            assert_eq!(absent, vec![vanished]);
        }
        other => panic!("expected a delta, got {other:?}"),
    }
}

/// A different client destroyed the message after this client read its
/// mailboxes, but before the destroy. The `notFound` from the server gives the
/// same result as an unknown uid.
#[test]
fn a_message_destroyed_before_its_expunge_lands_is_no_such_message() {
    let fixture = Fixture::start();
    let trash = fixture.edit(|account| account.seed_mailbox("Trash", Some(role::TRASH)));
    let uid = fixture.seed(&trash, "Deleted twice");

    let result = fixture
        .sync_rewriting("Email/set", not_destroyed("notFound"))
        .expunge_message(&uid, &trash);

    match result {
        Err(SyncError::NoSuchMessage(missing)) => assert_eq!(missing, uid),
        other => panic!("expected NoSuchMessage, got {other:?}"),
    }
}

/// The user must see all other refusals of the destroy. As "already gone",
/// Camel removes the message from the folder, but the server still has it.
#[test]
fn a_refused_expunge_is_reported_as_the_refusal() {
    let fixture = Fixture::start();
    let trash = fixture.edit(|account| account.seed_mailbox("Trash", Some(role::TRASH)));
    let uid = fixture.seed(&trash, "Not yours to delete");

    let result = fixture
        .sync_rewriting("Email/set", not_destroyed("forbidden"))
        .expunge_message(&uid, &trash);

    match result {
        Err(SyncError::Client(jmap_client::Error::Set(refusal))) => {
            assert_eq!(refusal.error_type, "forbidden");
        }
        other => panic!("expected the forbidden refusal, got {other:?}"),
    }
}

/// RFC 8620 §2 makes `maxObjectsInGet` an `UnsignedInt`, so 0 is valid, but
/// not usable. The client uses the same fallback as for a missing limit, not
/// fetches of zero ids.
#[test]
fn an_advertised_get_limit_of_zero_falls_back_rather_than_fetching_nothing() {
    let fixture = Fixture::start();
    let inbox = fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    let first = fixture.seed(&inbox, "First");
    let second = fixture.seed(&inbox, "Second");

    let sync = fixture.sync_rewriting_bodies(|body| {
        if let Some(core) = body
            .get_mut("capabilities")
            .and_then(|capabilities| capabilities.get_mut("urn:ietf:params:jmap:core"))
        {
            core["maxObjectsInGet"] = json!(0);
        }
    });
    let (_, messages) = sync.messages(&inbox).unwrap();

    let mut uids: Vec<Id> = messages.into_iter().map(|message| message.uid).collect();
    uids.sort();
    let mut expected = vec![first, second];
    expected.sort();
    assert_eq!(uids, expected);
}

/// An `Email` with no id cannot be a row. The listing fails, as a delta does;
/// it does not drop the message and show a complete folder.
#[test]
fn an_email_with_no_id_fails_the_listing() {
    let fixture = Fixture::start();
    let inbox = fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    fixture.seed(&inbox, "First");
    fixture.seed(&inbox, "Second");

    let result = fixture
        .sync_rewriting("Email/get", |invocation| {
            let list = invocation[1]["list"].as_array_mut().expect("a list");
            if let Some(first) = list.first_mut() {
                first.as_object_mut().expect("an object").remove("id");
            }
        })
        .messages(&inbox);

    assert!(
        matches!(
            result,
            Err(SyncError::Client(jmap_client::Error::Protocol(_)))
        ),
        "an Email with no id must fail the listing, got {result:?}"
    );
}

/// A message can move between two pages of the query, so the query can list
/// it twice. It gets one row, at its first position.
#[test]
fn a_message_that_the_query_lists_twice_keeps_its_first_position() {
    let fixture = Fixture::start();
    let inbox = fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    fixture.seed(&inbox, "First");
    fixture.seed(&inbox, "Second");
    let (_, plain) = fixture.sync().messages(&inbox).unwrap();
    let order: Vec<Id> = plain.into_iter().map(|message| message.uid).collect();
    assert_eq!(order.len(), 2);

    let (_, messages) = fixture
        .sync_rewriting("Email/query", |invocation| {
            let arguments = &mut invocation[1];
            let ids = arguments["ids"].as_array().expect("ids").clone();
            arguments["ids"] = json!([ids[1], ids[0], ids[1]]);
            arguments["total"] = json!(3);
        })
        .messages(&inbox)
        .unwrap();

    let uids: Vec<Id> = messages.into_iter().map(|message| message.uid).collect();
    assert_eq!(uids, vec![order[1].clone(), order[0].clone()]);
}

#[test]
fn a_move_into_another_account_without_the_mailboxes_of_the_original_destroys_nothing() {
    // The original is also in Work. An answer without `mailboxIds` must not
    // read as "only in the Inbox", or the move destroys the message in Work.
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox("Inbox", Some(role::INBOX));
    let work = fixture.seed_mailbox("Work", None);
    let uid = fixture.edit(|account| {
        let uid = account.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Alice", "alice@example.com"),
            "Filed twice",
            "text",
            "2026-01-15T09:00:00Z",
        ));
        let mut email = account.emails.get(&uid).unwrap().clone();
        email
            .mailbox_ids
            .get_or_insert_default()
            .insert(work.clone(), true);
        account
            .emails
            .transaction(|transaction| transaction.update(&uid, email));
        uid
    });
    let shared = Id::new("shared-account");
    let shared_archive = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Archive", None)
    };
    let sync = fixture.sync_rewriting("Email/get", |invocation| {
        for email in invocation[1]["list"].as_array_mut().into_iter().flatten() {
            if let Some(email) = email.as_object_mut() {
                email.remove("mailboxIds");
            }
        }
    });
    let filing = Filing::moved(inbox.clone(), shared_archive)
        .into_other_account(OtherAccount::Shared(shared));

    let moved = sync.transfer_as(&fixture.account_id, &uid, &filing);

    let left = fixture.edit(|account| account.emails.get(&uid).cloned());
    let mailboxes = left.and_then(|email| email.mailbox_ids).unwrap_or_default();
    assert!(
        mailboxes.contains_key(&work),
        "the move destroyed the message in Work ({moved:?})"
    );
}

/// A rewrite of the answer number `index` of the request that starts a listing.
fn in_first_request(
    index: usize,
    rewrite: impl Fn(&mut Value) + Send + Sync,
) -> impl Fn(&mut Value) + Send + Sync {
    move |body: &mut Value| {
        let answers = body
            .get_mut("methodResponses")
            .and_then(Value::as_array_mut)
            .filter(|answers| answers.len() == 4);
        if let Some(answers) = answers {
            rewrite(&mut answers[index]);
        }
    }
}

fn mailbox_with_three(fixture: &Fixture) -> (Id, Vec<Id>) {
    let inbox = fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    let ids = ["First", "Second", "Third"].map(|subject| fixture.seed(&inbox, subject));
    let (_, plain) = fixture.sync().messages(&inbox).unwrap();
    let order: Vec<Id> = plain.into_iter().map(|message| message.uid).collect();
    assert_eq!(order.len(), ids.len());
    (inbox, order)
}

/// A server that cannot use the result of an earlier call still gives a full listing.
#[test]
fn a_refused_first_page_is_fetched_again() {
    for index in [2, 3] {
        let fixture = Fixture::start();
        let (inbox, order) = mailbox_with_three(&fixture);
        let sync = fixture.sync_rewriting_bodies(in_first_request(
            index,
            method_error("invalidResultReference"),
        ));
        let before = fixture.server.api_requests();

        let (_, messages) = sync.messages(&inbox).unwrap();

        let uids: Vec<Id> = messages.into_iter().map(|message| message.uid).collect();
        assert_eq!(uids, order, "answer {index}");
        assert!(fixture.server.api_requests() - before <= 2);
    }
}

/// Without the state or the ids there is no listing, and an empty one would clear the folder.
#[test]
fn a_refused_state_or_query_fails_the_listing() {
    for index in [0, 1] {
        let fixture = Fixture::start();
        let (inbox, _) = mailbox_with_three(&fixture);

        let result = fixture
            .sync_rewriting_bodies(in_first_request(index, method_error("serverFail")))
            .messages(&inbox);

        assert!(
            matches!(
                result,
                Err(SyncError::Client(jmap_client::Error::Method(_)))
            ),
            "answer {index}: {result:?}"
        );
    }
}

/// The mailbox can change between the calls of one request. The full query decides
/// which messages are listed, and the state is from before it.
#[test]
fn a_change_inside_the_first_request_is_not_lost() {
    let fixture = Fixture::start();
    let (inbox, order) = mailbox_with_three(&fixture);
    let (kept, gone) = (order[1..].to_vec(), order[0].clone());

    // The first message left before the full query, but the first page still has it.
    let listed = kept.clone();
    let (_, messages) = fixture
        .sync_rewriting_bodies(in_first_request(1, move |answer| {
            answer[1]["ids"] = json!(listed);
            answer[1]["total"] = json!(2);
        }))
        .messages(&inbox)
        .unwrap();
    let uids: Vec<Id> = messages.into_iter().map(|message| message.uid).collect();
    assert_eq!(uids, kept);

    // The first page does not have a message that the full query has.
    let (state, messages) = fixture
        .sync_rewriting_bodies(in_first_request(3, move |answer| {
            answer[1]["state"] = json!("a later state");
            let list = answer[1]["list"].as_array_mut().expect("a list");
            list.retain(|email| email["id"] != gone.as_str());
        }))
        .messages(&inbox)
        .unwrap();
    let uids: Vec<Id> = messages.into_iter().map(|message| message.uid).collect();
    assert_eq!(uids, order);
    assert_ne!(state.as_str(), "a later state");
}

/// A server can limit the rate of the calls. The listing then waits and does not fail.
#[test]
fn a_rate_limit_in_the_first_request_does_not_fail_the_listing() {
    for index in [0, 1] {
        let fixture = Fixture::start();
        let (inbox, order) = mailbox_with_three(&fixture);
        let sync = fixture.sync_rewriting_bodies(in_first_request(index, method_error("limit")));

        let (_, messages) = sync.messages(&inbox).unwrap();

        let uids: Vec<Id> = messages.into_iter().map(|message| message.uid).collect();
        assert_eq!(uids, order, "answer {index}");
    }
}

/// List `count` messages in pages of `page` ids. A different client destroys the
/// messages `gone` after the first page. Gives the listed and the expected ids.
fn listing_with_a_removal(
    count: usize,
    page: u64,
    gone: std::ops::Range<usize>,
) -> (Vec<Id>, Vec<Id>) {
    let fixture = Fixture::started_with(MockServer::builder().query_page_size(page));
    let inbox = fixture.edit(|account| account.seed_mailbox("Inbox", Some(role::INBOX)));
    for n in 0..count {
        fixture.seed(&inbox, &format!("Message {n}"));
    }
    let (_, plain) = fixture.sync().messages(&inbox).unwrap();
    let mut stay: Vec<Id> = plain.into_iter().map(|message| message.uid).collect();
    assert_eq!(stay.len(), count);
    let gone: Vec<Id> = stay.drain(gone).collect();

    let other = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();
    let destroy = json!({ "accountId": fixture.account_id, "destroy": gone.clone() });
    let done = AtomicBool::new(false);
    let sync = fixture.sync_rewriting_bodies(move |body: &mut Value| {
        let is_query = body.to_string().contains("\"Email/query\"");
        if is_query && !done.swap(true, Ordering::SeqCst) {
            let using = ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"];
            other.single_call(&using, "Email/set", &destroy).unwrap();
        }
    });
    let (_, messages) = sync.messages(&inbox).unwrap();
    let listed = messages
        .into_iter()
        .map(|message| message.uid)
        // The next refresh reports these, because the state is from before.
        .filter(|uid| !gone.contains(uid))
        .collect();
    (listed, stay)
}

/// The later messages move forward when a message goes away. The next page must not
/// skip one of them, because no later refresh reports it.
#[test]
fn a_removal_between_two_pages_hides_no_other_message() {
    for (count, page, gone) in [
        (5, 2, 0..1),
        // The last id of the first page is gone.
        (5, 2, 1..2),
        (9, 3, 0..2),
        // The full first page is gone.
        (9, 3, 0..3),
        // The next page starts after the end.
        (6, 4, 0..4),
        (20, 8, 1..8),
    ] {
        let (listed, stay) = listing_with_a_removal(count, page, gone.clone());
        assert_eq!(listed, stay, "{count} messages, page {page}, gone {gone:?}");
    }
}
