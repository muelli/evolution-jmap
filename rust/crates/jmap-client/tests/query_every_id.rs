// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for `Client::query_every_id` and `Client::email_query_every_id` pagination and sorting.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jmap_blocking::limits::IdBudget;
use jmap_blocking::transport::{
    HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_blocking::{Client, Credentials, Error};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::{EmailQueryFilter, role};
use jmap_proto::methods::{Comparator, Filter};

const CAPABILITY_CORE: &str = "urn:ietf:params:jmap:core";
const CAPABILITY_MAIL: &str = "urn:ietf:params:jmap:mail";

fn seed_five_emails(server: &MockServer) -> (Id, Vec<Id>) {
    seed_emails(server, 5)
}

fn seed_emails(server: &MockServer, count: usize) -> (Id, Vec<Id>) {
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&account_id).unwrap();
    let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));

    let ids = (0..count)
        .map(|index| {
            account.seed_email(EmailSeed::new(
                inbox.clone(),
                ("Alice", "alice@example.com"),
                &format!("Message {index}"),
                "body",
                &format!("2026-08-{:02}T10:00:00Z", index + 1),
            ))
        })
        .collect();
    (account_id, ids)
}

#[test]
fn query_every_id_with_sort_ascending_and_descending() {
    let server = MockServer::builder().query_page_size(2).start();
    let (account_id, seeded_ids) = seed_five_emails(&server);
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let asc_sort = Some(vec![Comparator::ascending("receivedAt")]);
    let asc_ids = client
        .query_every_id(
            &[CAPABILITY_CORE, CAPABILITY_MAIL],
            "Email/query",
            &account_id,
            Filter::condition(EmailQueryFilter::default()),
            asc_sort,
        )
        .unwrap();

    assert_eq!(asc_ids.len(), 5);
    assert_eq!(asc_ids, seeded_ids);

    let desc_sort = Some(vec![Comparator::descending("receivedAt")]);
    let desc_ids = client
        .query_every_id(
            &[CAPABILITY_CORE, CAPABILITY_MAIL],
            "Email/query",
            &account_id,
            Filter::condition(EmailQueryFilter::default()),
            desc_sort,
        )
        .unwrap();

    assert_eq!(desc_ids.len(), 5);
    let mut expected_desc = seeded_ids.clone();
    expected_desc.reverse();
    assert_eq!(desc_ids, expected_desc);
}

#[test]
fn query_every_id_without_sort_returns_all_pages() {
    let server = MockServer::builder().query_page_size(2).start();
    let (account_id, _) = seed_five_emails(&server);
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let ids = client
        .query_every_id(
            &[CAPABILITY_CORE, CAPABILITY_MAIL],
            "Email/query",
            &account_id,
            Filter::condition(EmailQueryFilter::default()),
            None,
        )
        .unwrap();

    assert_eq!(ids.len(), 5);
}

#[test]
fn email_query_every_id_sorts_correctly() {
    let server = MockServer::builder().query_page_size(2).start();
    let (account_id, seeded_ids) = seed_five_emails(&server);
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let asc_ids = client
        .email_query_every_id(
            &account_id,
            EmailQueryFilter::default(),
            Some(vec![Comparator::ascending("receivedAt")]),
        )
        .unwrap();

    assert_eq!(asc_ids, seeded_ids);
}

#[test]
fn query_every_id_fails_when_page_hides_limit_and_count_disagrees_with_total() {
    let server = MockServer::builder()
        .query_page_size(2)
        .query_hides_limit()
        .start();
    let (account_id, _) = seed_five_emails(&server);
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let result = client.query_every_id(
        &[CAPABILITY_CORE, CAPABILITY_MAIL],
        "Email/query",
        &account_id,
        Filter::condition(EmailQueryFilter::default()),
        None,
    );

    match result {
        Err(Error::Protocol(message)) => {
            assert!(message.contains("Email/query"));
            assert!(message.contains("reports a total of 5"));
        }
        other => panic!("expected Error::Protocol for short total disagreement, got {other:?}"),
    }
}

#[test]
fn query_every_id_past_id_budget_is_refused() {
    let server = MockServer::builder().query_page_size(2).start();
    let (account_id, _) = seed_five_emails(&server);
    let client = Client::builder()
        .id_budget(IdBudget::new(3, usize::MAX))
        .connect(server.origin(), Credentials::none())
        .unwrap();

    let result = client.query_every_id(
        &[CAPABILITY_CORE, CAPABILITY_MAIL],
        "Email/query",
        &account_id,
        Filter::condition(EmailQueryFilter::default()),
        None,
    );

    match result {
        Err(Error::Protocol(message)) => {
            assert!(message.contains("Email/query"));
            assert!(message.contains("more ids than the budget"));
        }
        other => panic!("expected Error::Protocol for id budget exceeded, got {other:?}"),
    }
}

/// Passes each request on, and calls `after_first_page` one time after the first query page.
struct ChangeAfterFirstPage {
    inner: UreqTransport,
    after_first_page: Box<dyn Fn() + Send + Sync>,
    done: AtomicBool,
}

impl Transport for ChangeAfterFirstPage {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let response = self.inner.execute(request)?;
        let is_query = String::from_utf8_lossy(&response.body).contains("\"Email/query\"");
        if is_query && !self.done.swap(true, Ordering::SeqCst) {
            (self.after_first_page)();
        }
        Ok(response)
    }
}

/// Lists all emails, oldest first, with `change` between the first page and the second.
fn listed_with_a_change(
    server: &MockServer,
    account_id: &Id,
    change: impl Fn() + Send + Sync + 'static,
) -> Vec<Id> {
    Client::builder()
        .transport(ChangeAfterFirstPage {
            inner: UreqTransport::new(Duration::from_secs(10)),
            after_first_page: Box::new(change),
            done: AtomicBool::new(false),
        })
        .connect(server.origin(), Credentials::none())
        .unwrap()
        .email_query_every_id(
            account_id,
            EmailQueryFilter::default(),
            Some(vec![Comparator::ascending("receivedAt")]),
        )
        .unwrap()
}

/// The later objects move forward when an object goes away. The next page must not skip one.
#[test]
fn a_removal_between_two_pages_hides_no_other_object() {
    for (count, page, gone) in [
        (5, 2, 0..1),
        // The last id of the first page is gone.
        (5, 2, 1..2),
        // The full first page is gone.
        (9, 3, 0..3),
        // The next page starts after the end.
        (6, 4, 0..4),
        (20, 8, 1..8),
    ] {
        let server = MockServer::builder().query_page_size(page).start();
        let (account_id, seeded) = seed_emails(&server, count);
        let other = Client::connect(server.origin(), Credentials::none()).unwrap();
        let destroy =
            serde_json::json!({ "accountId": account_id, "destroy": seeded[gone.clone()] });

        let ids = listed_with_a_change(&server, &account_id, move || {
            other
                .single_call(&[CAPABILITY_CORE, CAPABILITY_MAIL], "Email/set", &destroy)
                .unwrap();
        });

        let still_there = |id: &&Id| !seeded[gone.clone()].contains(id);
        let listed: Vec<&Id> = ids.iter().filter(still_there).collect();
        let expected: Vec<&Id> = seeded.iter().filter(still_there).collect();
        assert_eq!(
            listed, expected,
            "{count} objects, page {page}, gone {gone:?}"
        );
    }
}

/// A page of one id cannot start at the last known id and have a new one.
#[test]
fn pages_of_one_id_give_every_id() {
    let server = MockServer::builder().query_page_size(1).start();
    let (account_id, seeded) = seed_five_emails(&server);

    let ids = listed_with_a_change(&server, &account_id, || {});

    assert_eq!(ids, seeded);
}

/// Then the second page has only the last known id, but it is not the end of the list.
#[test]
fn a_server_that_lowers_its_limit_to_one_gives_every_id() {
    let server = MockServer::builder().query_page_size(3).start();
    let (account_id, seeded) = seed_five_emails(&server);
    let state = server.state();

    let ids = listed_with_a_change(&server, &account_id, move || {
        state.lock().unwrap().query_page_size = Some(1);
    });

    assert_eq!(ids, seeded);
}

/// Each page after the first has one known id, and no page is asked for two times.
#[test]
fn an_unchanged_list_needs_no_extra_page() {
    let server = MockServer::builder().query_page_size(3).start();
    let (account_id, seeded) = seed_five_emails(&server);
    let before = server.api_requests();

    let ids = listed_with_a_change(&server, &account_id, || {});

    assert_eq!(ids, seeded);
    // The pages start at 0, 2 and 4. The last one has only the last known id.
    assert_eq!(server.api_requests() - before, 3);
}
