// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Listing a mailbox against a mock server: the `Email/query` and `Email/get`
//! answers, and the two limits that a server can apply to them.

use jmap_client::limits::IdBudget;
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::mail::{keyword, role};

mod common;
use common::Fixture;

impl Fixture {
    /// Seed a mailbox with `count` messages, one hour apart, *newest first*.
    /// Creation order (and thus id order) is then the reverse of the listing
    /// order. With the opposite order, a wrong answer can look correct.
    fn seed_mailbox_with(&self, name: &str, role: Option<&str>, count: u32) -> Id {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        let mailbox = account.seed_mailbox(name, role);
        for index in 0..count {
            account.seed_email(EmailSeed::new(
                mailbox.clone(),
                ("Bob", "bob@example.com"),
                &format!("Message {index}"),
                "text",
                &format!("2026-01-15T{:02}:00:00Z", 23 - index % 24),
            ));
        }
        mailbox
    }

    /// The subjects of a listing, in the order of the answer.
    fn subjects(messages: &[jmap_mail_sync::MessageSummary]) -> Vec<&str> {
        messages
            .iter()
            .map(|message| message.subject.as_deref().unwrap_or_default())
            .collect()
    }
}

#[test]
fn a_mailboxs_messages_come_back_oldest_first() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 3);

    let (_, messages) = fixture.sync().messages(&inbox).unwrap();

    assert_eq!(
        Fixture::subjects(&messages),
        ["Message 2", "Message 1", "Message 0"],
        "the newest message was seeded first and belongs last"
    );
    assert!(
        messages
            .windows(2)
            .all(|pair| pair[0].received_at < pair[1].received_at),
        "the order the server sorted in has to survive the fetch"
    );
}

#[test]
fn only_the_mailbox_asked_about_is_listed() {
    let fixture = Fixture::start();
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 2);
    let sent = fixture.seed_mailbox_with("Sent", Some(role::SENT), 1);

    let sync = fixture.sync();

    assert_eq!(sync.messages(&inbox).unwrap().1.len(), 2);
    assert_eq!(sync.messages(&sent).unwrap().1.len(), 1);
}

#[test]
fn an_empty_mailbox_lists_nothing() {
    let fixture = Fixture::start();
    let empty = fixture.seed_mailbox_with("Archive", Some(role::ARCHIVE), 0);

    assert!(fixture.sync().messages(&empty).unwrap().1.is_empty());
}

#[test]
fn a_mailbox_the_account_does_not_have_lists_nothing() {
    let fixture = Fixture::start();
    fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 1);

    let (_, messages) = fixture
        .sync()
        .messages(&Id::new("no-such-mailbox"))
        .unwrap();

    assert!(
        messages.is_empty(),
        "a filter matching nothing is an empty answer, not a failure"
    );
}

#[test]
fn the_flags_a_listing_carries_are_the_servers_keywords() {
    let fixture = Fixture::start();
    let inbox = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&fixture.account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(
            EmailSeed::new(
                inbox.clone(),
                ("Bob", "bob@example.com"),
                "Read and answered",
                "text",
                "2026-01-15T09:00:00Z",
            )
            .keyword(keyword::SEEN)
            .keyword(keyword::ANSWERED),
        );
        inbox
    };

    let (_, messages) = fixture.sync().messages(&inbox).unwrap();

    let [message] = messages.as_slice() else {
        panic!("one message, got {}", messages.len());
    };
    assert!(message.flags.seen && message.flags.answered);
    assert!(!message.flags.flagged);
    assert_eq!(message.from.len(), 1);
    assert_eq!(message.from[0].email, "bob@example.com");
    assert_eq!(message.received_at, Some(1_768_467_600));
    assert!(message.blob_id.is_some(), "the body has to be fetchable");
}

#[test]
fn more_messages_than_one_get_may_ask_about_are_fetched_in_several() {
    // Two ids per `Email/get` and five messages make three calls. A single call
    // gets `requestTooLarge`.
    let fixture = Fixture::started_with(MockServer::builder().objects_in_get(2));
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 5);

    let (_, messages) = fixture.sync().messages(&inbox).unwrap();

    assert_eq!(messages.len(), 5);
    assert_eq!(
        Fixture::subjects(&messages),
        [
            "Message 4",
            "Message 3",
            "Message 2",
            "Message 1",
            "Message 0"
        ],
        "chunking must not reorder the query's answer"
    );
}

#[test]
fn a_server_that_pages_its_query_answer_is_read_to_the_end() {
    // A server can limit a `/query` answer without a client request (RFC 8620
    // §5.5). If the client stops at the first page, most of the mail is missing.
    let fixture = Fixture::started_with(MockServer::builder().query_page_size(2));
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 5);

    let (_, messages) = fixture.sync().messages(&inbox).unwrap();

    assert_eq!(messages.len(), 5);
    assert_eq!(
        Fixture::subjects(&messages),
        [
            "Message 4",
            "Message 3",
            "Message 2",
            "Message 1",
            "Message 0"
        ],
        "a page boundary must not reorder or duplicate anything"
    );
}

#[test]
fn a_query_that_drops_messages_without_a_limit_fails_the_list() {
    // EDS removes from its cache each message that the list does not have.
    let fixture =
        Fixture::started_with(MockServer::builder().query_page_size(2).query_hides_limit());
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 5);

    match fixture.sync().messages(&inbox) {
        Err(jmap_mail_sync::SyncError::Client(jmap_client::Error::Protocol(message))) => {
            assert!(message.contains("total"), "{message}");
        }
        other => panic!("a short list passed as the whole mailbox: {other:?}"),
    }
}

/// The listing of `mailbox` by a client with `budget`.
fn messages_within(
    fixture: &Fixture,
    mailbox: &Id,
    budget: IdBudget,
) -> Result<Vec<jmap_mail_sync::MessageSummary>, jmap_mail_sync::SyncError> {
    let client = Client::builder()
        .id_budget(budget)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    MailSync::new(client, fixture.account_id.clone())
        .messages(mailbox)
        .map(|(_, messages)| messages)
}

#[test]
fn a_query_past_the_id_budget_is_refused() {
    // Each page is small, but the pages together can fill the memory. The
    // client stops at the budget for one sync.
    let fixture = Fixture::started_with(MockServer::builder().query_page_size(2));
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 5);

    match messages_within(&fixture, &inbox, IdBudget::new(4, usize::MAX)) {
        Err(jmap_mail_sync::SyncError::Client(jmap_client::Error::Protocol(message))) => {
            assert!(
                message.contains("Email/query") && message.contains("budget"),
                "{message}"
            );
        }
        other => panic!("five ids passed a budget of four: {other:?}"),
    }
    let exact = messages_within(&fixture, &inbox, IdBudget::new(5, usize::MAX));
    assert_eq!(exact.unwrap().len(), 5);
}

/// ROADMAP item 179(d): `Email/query` and `Email/get` are method calls under
/// one `accountId`, so listing a shared mailbox must carry that account, not
/// the sync's own one. `messages_as` is the entry point a caller that
/// resolved the owning account (`FolderTree::owning_account`) uses instead
/// of `messages`.
#[test]
fn messages_as_lists_the_named_account_not_the_syncs_own() {
    let fixture = Fixture::start();

    let shared = Id::new("A2");
    let shared_inbox = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        let inbox = sharer.seed_mailbox("Inbox", None);
        sharer.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        inbox
    };

    let (_, messages) = fixture
        .sync()
        .messages_as(&shared, &shared_inbox)
        .expect("the listing to read the named shared account");

    assert_eq!(
        Fixture::subjects(&messages),
        ["Lunch?"],
        "the message lives in the shared account, not this sync's own"
    );
}

/// ROADMAP item 179(d), the delta half: `messages_since_as` is the entry
/// point a caller that resolved the owning account uses instead of
/// `messages_since`.
#[test]
fn messages_since_as_reads_changes_from_the_named_account_not_the_syncs_own() {
    let fixture = Fixture::start();

    let shared = Id::new("A2");
    let shared_inbox = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Inbox", None)
    };

    let sync = fixture.sync();
    let (since, _) = sync
        .messages_as(&shared, &shared_inbox)
        .expect("the first listing of the shared mailbox");

    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.account_mut(&shared).unwrap();
        sharer.deliver_email(EmailSeed::new(
            shared_inbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
    }

    let update = sync
        .messages_since_as(&shared, &shared_inbox, &since, 0)
        .expect("the delta to read the named shared account");

    match update {
        jmap_mail_sync::MessageUpdate::Changed { present, .. } => {
            assert_eq!(Fixture::subjects(&present), ["Lunch?"]);
        }
        jmap_mail_sync::MessageUpdate::Relisted { messages, .. } => {
            assert_eq!(Fixture::subjects(&messages), ["Lunch?"]);
        }
        other => panic!("expected the new message to be reported, got {other:?}"),
    }
}

#[test]
fn a_server_that_never_stops_paging_is_given_up_on_rather_than_looped_forever() {
    // A server that always sends a limited, non-empty page, for each
    // `position`, is out of spec (RFC 8620 §5.5). The client must stop with an
    // error, not hang.
    let fixture = Fixture::started_with(
        MockServer::builder()
            .query_page_size(2)
            .query_never_terminates(),
    );
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), 5);

    let error = fixture.sync().messages(&inbox).unwrap_err();

    match error {
        jmap_mail_sync::SyncError::Client(jmap_client::Error::Protocol(message)) => {
            assert!(
                message.contains("never stopped"),
                "unexpected protocol error: {message}"
            );
        }
        other => panic!("expected a protocol error, got {other:?}"),
    }
}

/// The number of requests that one listing of a mailbox with `count` messages needs.
fn requests_of_a_listing(server: MockServerBuilder, count: u32) -> usize {
    let fixture = Fixture::started_with(server);
    let inbox = fixture.seed_mailbox_with("Inbox", Some(role::INBOX), count);
    let sync = fixture.sync();
    let before = fixture.server.api_requests();

    let (state, messages) = sync.messages(&inbox).unwrap();

    let expected: Vec<String> = (0..count).rev().map(|n| format!("Message {n}")).collect();
    assert_eq!(Fixture::subjects(&messages), expected);
    let requests = fixture.server.api_requests() - before;
    assert_eq!(
        state,
        sync.client().email_state(&fixture.account_id).unwrap()
    );
    requests
}

#[test]
fn a_mailbox_of_one_page_needs_one_request() {
    for count in [0, 1, 5] {
        let requests = requests_of_a_listing(MockServer::builder(), count);
        assert_eq!(requests, 1, "for {count} messages");
    }
}

#[test]
fn a_longer_mailbox_needs_one_more_request_for_each_further_page() {
    let server = || MockServer::builder().objects_in_get(2);
    assert_eq!(requests_of_a_listing(server(), 2), 1);
    assert_eq!(requests_of_a_listing(server(), 3), 2);
    assert_eq!(requests_of_a_listing(server(), 5), 3);
}

#[test]
fn a_server_that_takes_few_calls_in_a_request_gets_one_call_in_each() {
    let requests = requests_of_a_listing(MockServer::builder().calls_in_request(3), 5);
    assert_eq!(requests, 3);
}
