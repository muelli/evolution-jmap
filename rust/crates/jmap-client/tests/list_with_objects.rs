// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `contact_list` and `event_list` give the state, the ids and the objects of a collection.
//! One request has all three. When it gives no usable part, that part is asked for on its own.

use std::sync::Arc;

use jmap_blocking::transport::{
    HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_blocking::{Client, Credentials, Error, Listing};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, CalendarEventQueryFilter};
use jmap_proto::contacts::{ContactCard, ContactCardQueryFilter};
use serde_json::{Value, json};

/// The number of answers in the request that starts a list.
const FIRST_REQUEST: usize = 4;

type RewriteAnswers = dyn Fn(&mut Vec<Value>) + Send + Sync;

/// Passes each request on, and gives the answers of the first request to `rewrite`.
struct Rewrite {
    inner: UreqTransport,
    rewrite: Arc<RewriteAnswers>,
}

impl Transport for Rewrite {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let mut response = self.inner.execute(request)?;
        if let Ok(mut body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(answers) = body["methodResponses"].as_array_mut()
            && answers.len() == FIRST_REQUEST
        {
            (self.rewrite)(answers);
            response.body = serde_json::to_vec(&body).unwrap();
        }
        Ok(response)
    }
}

/// Passes each request on. The session has a `maxObjectsInGet` of 0.
struct ZeroObjectsInGet(UreqTransport);

impl Transport for ZeroObjectsInGet {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let mut response = self.0.execute(request)?;
        if let Ok(mut body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(limit) =
                body.pointer_mut("/capabilities/urn:ietf:params:jmap:core/maxObjectsInGet")
        {
            *limit = json!(0);
            response.body = serde_json::to_vec(&body).unwrap();
        }
        Ok(response)
    }
}

struct Fixture {
    server: MockServer,
    account_id: Id,
    book: Id,
    cards: Vec<Id>,
}

fn card(book: &Id, name: &str) -> ContactCard {
    serde_json::from_value(json!({
        "@type": "Card",
        "version": "1.0",
        "uid": name,
        "name": { "full": name },
        "addressBookIds": { book.as_str(): true },
    }))
    .unwrap()
}

/// A server with `count` cards in one book, and one card in another book.
fn fixture(server: MockServerBuilder, count: usize) -> Fixture {
    let server = server.start();
    let account_id = server.account_id();
    let (book, other) = server.with_account_mut(account_id.clone(), |account| {
        (
            account.seed_address_book("Personal", true),
            account.seed_address_book("Work", false),
        )
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let create = |card| {
        let created = client.contact_create(&account_id, &card).unwrap();
        created.id.unwrap()
    };
    create(card(&other, "Somebody Else"));
    let cards = (0..count)
        .map(|n| create(card(&book, &format!("Card {n}"))))
        .collect();
    Fixture {
        server,
        account_id,
        book,
        cards,
    }
}

impl Fixture {
    /// The list of the book with rewritten answers, and the number of its requests.
    fn list(
        &self,
        rewrite: impl Fn(&mut Vec<Value>) + Send + Sync + 'static,
    ) -> (usize, Result<Listing<ContactCard>, Error>) {
        let client = Client::builder()
            .transport(Rewrite {
                inner: UreqTransport::default(),
                rewrite: Arc::new(rewrite),
            })
            .connect(self.server.origin(), Credentials::none())
            .unwrap();
        let before = self.server.api_requests();
        let filter = ContactCardQueryFilter::in_address_book(self.book.clone());
        let listing = client.contact_list(&self.account_id, filter);
        (self.server.api_requests() - before, listing)
    }
}

fn sorted<'a>(ids: impl IntoIterator<Item = &'a Id>) -> Vec<Id> {
    let mut ids: Vec<Id> = ids.into_iter().cloned().collect();
    ids.sort();
    ids
}

/// Checks that `listing` has exactly the objects `ids`, each one time.
fn assert_lists(listing: &Listing<ContactCard>, ids: &[Id]) {
    assert_eq!(sorted(&listing.ids), sorted(ids));
    let objects = listing.objects.list.iter().filter_map(|c| c.id.as_ref());
    assert_eq!(sorted(objects), sorted(ids));
    assert_eq!(listing.objects.invalid.len(), 0);
}

fn error(kind: &str, answer: &mut Value) {
    *answer = json!(["error", { "type": kind }, answer[2]]);
}

#[test]
fn a_book_of_one_page_needs_one_request() {
    for count in [0, 1, 5] {
        let fixture = fixture(MockServer::builder(), count);
        let (requests, listing) = fixture.list(|_| {});
        assert_lists(&listing.unwrap(), &fixture.cards);
        assert_eq!(requests, 1, "for {count} cards");
    }
}

#[test]
fn each_further_page_needs_one_more_request() {
    for (count, expected) in [(2, 1), (3, 2), (5, 3)] {
        let fixture = fixture(MockServer::builder().objects_in_get(2), count);
        let (requests, listing) = fixture.list(|_| {});
        assert_lists(&listing.unwrap(), &fixture.cards);
        assert_eq!(requests, expected, "for {count} cards");
    }
}

/// The client ignores a `maxObjectsInGet` of 0, which no `/get` could obey.
#[test]
fn a_page_size_of_zero_does_not_empty_the_first_page() {
    let fixture = fixture(MockServer::builder(), 3);
    let client = Client::builder()
        .transport(ZeroObjectsInGet(UreqTransport::default()))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let before = fixture.server.api_requests();
    let filter = ContactCardQueryFilter::in_address_book(fixture.book.clone());
    let listing = client.contact_list(&fixture.account_id, filter).unwrap();
    assert_lists(&listing, &fixture.cards);
    assert_eq!(fixture.server.api_requests() - before, 1);
}

/// The ids can also come in pages.
#[test]
fn a_query_with_pages_gives_each_card() {
    let fixture = fixture(MockServer::builder().query_page_size(2), 5);
    let (_, listing) = fixture.list(|_| {});
    assert_lists(&listing.unwrap(), &fixture.cards);
}

#[test]
fn a_server_that_takes_few_calls_gets_one_call_in_each_request() {
    let fixture = fixture(MockServer::builder().calls_in_request(3), 5);
    let (requests, listing) = fixture.list(|_| {});
    assert_lists(&listing.unwrap(), &fixture.cards);
    assert_eq!(requests, 3);
}

/// A rate limit or a server that cannot use the result of an earlier call. The state is
/// the main call: the client waits and tries it again after a rate limit.
#[test]
fn a_refused_part_is_asked_for_on_its_own() {
    for (index, kind) in [
        (1, "limit"),
        (1, "serverUnavailable"),
        (2, "limit"),
        (3, "invalidResultReference"),
        (3, "requestTooLarge"),
    ] {
        let fixture = fixture(MockServer::builder(), 3);
        let (requests, listing) = fixture.list(move |answers| error(kind, &mut answers[index]));
        assert_lists(&listing.unwrap(), &fixture.cards);
        assert!(requests <= 2, "{kind} for answer {index}: {requests}");
    }
}

/// Without a state there is no list: a later delta could not start.
#[test]
fn a_refused_state_fails_the_list() {
    let fixture = fixture(MockServer::builder(), 3);
    let (_, listing) = fixture.list(|answers| error("serverFail", &mut answers[0]));
    assert!(matches!(listing, Err(Error::Method(_))), "{listing:?}");
}

/// The book can change between the calls of one request. The query of all ids decides what
/// the list has, and the state is from before it.
#[test]
fn a_change_inside_the_request_is_not_lost() {
    let fixture = fixture(MockServer::builder(), 3);
    let gone = fixture.cards[0].clone();
    let kept = fixture.cards[1..].to_vec();

    let ids = kept.clone();
    let (_, listing) = fixture.list(move |answers| {
        answers[1][1]["ids"] = json!(ids);
        answers[1][1]["total"] = json!(ids.len());
    });
    assert_lists(&listing.unwrap(), &kept);

    let (_, listing) = fixture.list(move |answers| {
        answers[1][1]["queryState"] = json!("later");
        answers[3][1]["state"] = json!("later");
        let list = answers[3][1]["list"].as_array_mut().unwrap();
        list.retain(|card| card["id"] != gone.as_str());
    });
    let listing = listing.unwrap();
    assert_lists(&listing, &fixture.cards);
    assert_ne!(listing.state.as_str(), "later");
}

/// A change after the state must come with the next `/changes`, so no later state may replace it.
#[test]
fn the_state_is_not_the_one_of_the_objects() {
    let one_page = fixture(MockServer::builder(), 3);
    let (_, listing) = one_page.list(|answers| answers[3][1]["state"] = json!("later"));
    assert_ne!(listing.unwrap().state.as_str(), "later");
}

/// The caller keeps the old copy of a card that does not parse, so it must learn its id.
#[test]
fn a_card_that_does_not_parse_is_named_one_time() {
    let fixture = fixture(MockServer::builder(), 3);
    let (requests, listing) =
        fixture.list(|answers| answers[3][1]["list"][0]["addressBookIds"] = json!("none"));
    let objects = listing.unwrap().objects;

    assert_eq!(requests, 1);
    assert_eq!(objects.list.len(), 2);
    assert_eq!(objects.invalid.len(), 1);
    let named = objects.invalid[0].id.as_ref().unwrap();
    assert!(fixture.cards.contains(named));
}

/// A card without an id is asked for again, and the second answer is the one that counts.
#[test]
fn a_card_without_an_id_is_asked_for_again() {
    let fixture = fixture(MockServer::builder(), 3);
    let (requests, listing) = fixture.list(|answers| {
        let card = answers[3][1]["list"][0].as_object_mut().unwrap();
        card.remove("id");
    });
    assert_lists(&listing.unwrap(), &fixture.cards);
    assert_eq!(requests, 2);
}

/// Stalwart sends the text of a reminder only to a get that names it.
#[test]
fn events_have_the_texts_of_their_reminders() {
    let server = MockServer::builder().alert_ical_only_when_named().start();
    let account_id = server.account_id();
    let calendar = server.with_account_mut(account_id.clone(), |account| {
        account.seed_calendar("Personal", true)
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let event: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "version": "2.0",
        "uid": "event-1",
        "title": "Planning",
        "start": "2027-01-05T10:00:00",
        "duration": "PT1H",
        "alerts": { "k1": {
            "@type": "Alert",
            "trigger": { "@type": "OffsetTrigger", "offset": "-PT15M" },
            "iCalendar": { "name": "valarm" },
        } },
        "calendarIds": { calendar.as_str(): true },
    }))
    .unwrap();
    client.event_create(&account_id, &event).unwrap();
    let before = server.api_requests();

    let listing = client
        .event_list(&account_id, CalendarEventQueryFilter::in_calendar(calendar))
        .unwrap();

    assert_eq!(server.api_requests() - before, 2);
    let alerts = listing.objects.list[0].alerts.as_ref().unwrap();
    assert_eq!(alerts["k1"]["iCalendar"]["name"], "valarm");
}
