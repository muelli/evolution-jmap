// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `contact_set_and_get` and `event_set_and_get` write an object and read it in one request.
//! When the read gives no usable answer, the write still counts and the caller gets no object.

use jmap_blocking::transport::{
    HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_blocking::{Client, Credentials, Error, expect_created, expect_updated};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, CalendarEventSetRequest};
use jmap_proto::contacts::ContactCard;
use jmap_proto::methods::SetRequest;
use serde_json::{Value, json};

/// Passes each request on, and gives each answer to `rewrite`.
struct Rewrite {
    inner: UreqTransport,
    rewrite: fn(&mut Value),
}

impl Transport for Rewrite {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let mut response = self.inner.execute(request)?;
        if let Ok(mut body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(answers) = body.get_mut("methodResponses")
        {
            answers
                .as_array_mut()
                .into_iter()
                .flatten()
                .for_each(self.rewrite);
            response.body = serde_json::to_vec(&body).unwrap();
        }
        Ok(response)
    }
}

struct Fixture {
    _server: MockServer,
    client: Client,
    account_id: Id,
    book: Id,
    calendar: Id,
}

fn fixture(server: MockServerBuilder, rewrite: fn(&mut Value)) -> Fixture {
    let server = server.start();
    let account_id = server.account_id();
    let (book, calendar) = server.with_account_mut(account_id.clone(), |account| {
        (
            account.seed_address_book("Personal", true),
            account.seed_calendar("Personal", true),
        )
    });
    let client = Client::builder()
        .transport(Rewrite {
            inner: UreqTransport::default(),
            rewrite,
        })
        .connect(server.origin(), Credentials::none())
        .unwrap();
    Fixture {
        _server: server,
        client,
        account_id,
        book,
        calendar,
    }
}

impl Fixture {
    fn card(&self, uid: Option<&str>) -> ContactCard {
        let mut card = json!({
            "@type": "Card",
            "version": "1.0",
            "name": { "full": "Vera Oldenburg" },
            "addressBookIds": { self.book.as_str(): true },
        });
        if let Some(uid) = uid {
            card["uid"] = json!(uid);
        }
        serde_json::from_value(card).unwrap()
    }

    fn create_card(&self) -> SetRequest<ContactCard> {
        SetRequest::new(self.account_id.clone()).create("new", self.card(Some("card-1")))
    }

    fn create_event(&self) -> CalendarEventSetRequest {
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
            "calendarIds": { self.calendar.as_str(): true },
        }))
        .unwrap();
        CalendarEventSetRequest::new(SetRequest::new(self.account_id.clone()).create("new", event))
    }

    fn cards(&self) -> usize {
        self.client.contact_cards(&self.account_id).unwrap().len()
    }
}

fn unchanged(_: &mut Value) {}

/// Changes the arguments of each answer to `method`.
fn change(answer: &mut Value, method: &str, key: &str, value: Value) {
    if answer[0] == method {
        answer[1][key] = value;
    }
}

#[test]
fn a_create_and_an_update_give_the_stored_card() {
    let fixture = fixture(MockServer::builder().terse_contact_create(), unchanged);

    let (response, read) = fixture
        .client
        .contact_set_and_get(&fixture.create_card())
        .unwrap();
    let id = expect_created(&response, "new").unwrap().id.unwrap();
    let read = read.expect("the created card");
    assert_eq!(read.id.as_ref(), Some(&id));
    assert_eq!(read.uid.as_deref(), Some("card-1"));

    let patch = json!({ "name/full": "Vera Neu" });
    let update = SetRequest::new(fixture.account_id.clone()).update(id.clone(), patch);
    let (response, read) = fixture.client.contact_set_and_get(&update).unwrap();
    expect_updated(&response, &id).unwrap();
    let name = read.expect("the updated card").name.unwrap();
    assert_eq!(name.full.as_deref(), Some("Vera Neu"));
}

#[test]
fn a_read_of_a_different_state_gives_no_object() {
    let fixture = fixture(MockServer::builder(), |answer| {
        change(answer, "ContactCard/get", "state", json!("older"));
        change(answer, "CalendarEvent/get", "state", json!("older"));
    });

    let (response, read) = fixture
        .client
        .contact_set_and_get(&fixture.create_card())
        .unwrap();
    expect_created(&response, "new").unwrap();
    assert!(read.is_none());

    let (response, read) = fixture
        .client
        .event_set_and_get(&fixture.create_event())
        .unwrap();
    expect_created(&response, "new").unwrap();
    assert!(read.is_none());
}

#[test]
fn a_refused_read_does_not_hide_a_write_that_worked() {
    let fixture = fixture(MockServer::builder(), |answer| {
        if answer[0] == "ContactCard/get" {
            answer[0] = json!("error");
            answer[1] = json!({ "type": "limit" });
        }
    });

    let (response, read) = fixture
        .client
        .contact_set_and_get(&fixture.create_card())
        .unwrap();

    expect_created(&response, "new").unwrap();
    assert!(read.is_none());
}

#[test]
fn a_read_without_the_object_or_with_it_two_times_gives_no_object() {
    let empty: fn(&mut Value) = |answer| change(answer, "ContactCard/get", "list", json!([]));
    let twice: fn(&mut Value) = |answer| {
        if answer[0] == "ContactCard/get" {
            let list = answer[1]["list"].as_array_mut().unwrap();
            list.extend(list.clone());
        }
    };
    for rewrite in [empty, twice] {
        let fixture = fixture(MockServer::builder(), rewrite);
        let (response, read) = fixture
            .client
            .contact_set_and_get(&fixture.create_card())
            .unwrap();
        expect_created(&response, "new").unwrap();
        assert!(read.is_none());
    }
}

/// A save of such an event could remove the text of the reminder.
#[test]
fn an_event_whose_reminder_texts_are_not_readable_is_not_given() {
    let fixture = fixture(
        MockServer::builder().alert_ical_only_when_named(),
        |answer| {
            if answer[0] == "CalendarEvent/get"
                && !answer[1]["list"][0]["alerts"]["k1"]["iCalendar"].is_null()
            {
                answer[0] = json!("error");
                answer[1] = json!({ "type": "serverFail" });
            }
        },
    );

    let (response, read) = fixture
        .client
        .event_set_and_get(&fixture.create_event())
        .unwrap();

    expect_created(&response, "new").unwrap();
    assert!(read.is_none());
}

#[test]
fn an_event_comes_with_its_reminder_texts() {
    let fixture = fixture(
        MockServer::builder().alert_ical_only_when_named(),
        unchanged,
    );

    let (_, read) = fixture
        .client
        .event_set_and_get(&fixture.create_event())
        .unwrap();

    let alerts = read.expect("the created event").alerts.unwrap();
    assert_eq!(alerts["k1"]["iCalendar"], json!({ "name": "valarm" }));
}

#[test]
fn a_write_that_only_fits_without_the_reads_goes_out_alone() {
    let mut size = 0;
    for bytes in (200..900).step_by(20) {
        let fixture = fixture(MockServer::builder().size_request(bytes), unchanged);
        match fixture.client.contact_set_and_get(&fixture.create_card()) {
            Err(Error::RequestTooLarge { .. }) => continue,
            Ok((response, read)) => {
                expect_created(&response, "new").unwrap();
                assert!(read.is_none(), "the reads fit into {bytes} bytes");
                size = bytes;
                break;
            }
            Err(error) => panic!("{error}"),
        }
    }
    assert!(size > 0, "the write never fits");
}

#[test]
fn a_request_for_a_different_number_of_objects_only_writes() {
    let fixture = fixture(MockServer::builder(), unchanged);
    let two = fixture
        .create_card()
        .create("other", fixture.card(Some("card-2")));
    let (response, read) = fixture.client.contact_set_and_get(&two).unwrap();
    assert!(read.is_none());
    let first = expect_created(&response, "new").unwrap().id.unwrap();
    let second = expect_created(&response, "other").unwrap().id.unwrap();

    let patch = json!({ "name/full": "Vera Neu" });
    let mixed = SetRequest::new(fixture.account_id.clone())
        .update(first.clone(), patch)
        .destroy(second);
    let (response, read) = fixture.client.contact_set_and_get(&mixed).unwrap();
    assert!(expect_updated(&response, &first).is_ok());
    assert!(read.is_none());
    assert_eq!(fixture.cards(), 1);

    // No `uid`: a query cannot find the new card.
    let no_uid = SetRequest::new(fixture.account_id.clone()).create("new", fixture.card(None));
    let (response, read) = fixture.client.contact_set_and_get(&no_uid).unwrap();
    expect_created(&response, "new").unwrap();
    assert!(read.is_none());
}

#[test]
fn a_refused_write_is_in_the_response_and_gives_no_object() {
    let fixture = fixture(MockServer::builder().max_contact_size(10), unchanged);

    let (response, read) = fixture
        .client
        .contact_set_and_get(&fixture.create_card())
        .unwrap();

    assert!(matches!(
        expect_created(&response, "new"),
        Err(Error::Set(_))
    ));
    assert!(read.is_none());
    assert_eq!(fixture.cards(), 0);
}
