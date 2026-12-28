// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Online contact creates through `EBookMetaBackend` when the read after create
//! fails, when a concurrent refresh races with a failing load, or when the
//! create response is lost and the user clicks Save a second time.

mod common;

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::live::LiveBookBackend;
use jmap_backend_book::backend::JmapBookBackend;
use jmap_book_sync::BookSync;
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer, MockServerBuilder};
use jmap_proto::contacts::ContactCard;
use serde_json::Value;

const WAIT: Duration = Duration::from_secs(10);
const DORA: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:pas-id-68A2F1C400000001\r\n\
FN:Dora Dean\r\n\
N:Dean;Dora;;;\r\n\
NOTE:Lunch\r\n\
END:VCARD\r\n";

#[derive(Default)]
struct FaultState {
    fail_get_status: Option<u16>,
    fail_set_status: Option<u16>,
    drop_next_create_response: bool,
}

#[derive(Clone, Default)]
struct FaultHandle(Arc<Mutex<FaultState>>);

impl FaultHandle {
    fn set(&self, f: impl FnOnce(&mut FaultState)) {
        f(&mut self.0.lock().unwrap());
    }
}

struct FaultTransport {
    inner: UreqTransport,
    state: Arc<Mutex<FaultState>>,
}

impl Transport for FaultTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let first_call = (request.method == HttpMethod::Post)
            .then_some(request.body)
            .flatten()
            .and_then(|body| serde_json::from_slice::<Value>(body).ok());

        let is_create = first_call.as_ref().is_some_and(|body| {
            body["methodCalls"][0][0] == "ContactCard/set"
                && body["methodCalls"][0][1]["create"].is_object()
        });

        if let Some(body) = &first_call {
            let method = body["methodCalls"][0][0].as_str().unwrap_or("");
            let state = self.state.lock().unwrap();
            if method == "ContactCard/get"
                && let Some(status) = state.fail_get_status
            {
                return Ok(HttpResponse {
                    status,
                    content_type: Some("text/plain".to_owned()),
                    body: b"service unavailable".to_vec(),
                    final_url: request.url.to_owned(),
                });
            }
            if method == "ContactCard/set"
                && let Some(status) = state.fail_set_status
            {
                return Ok(HttpResponse {
                    status,
                    content_type: Some("text/plain".to_owned()),
                    body: b"service unavailable".to_vec(),
                    final_url: request.url.to_owned(),
                });
            }
        }

        let response = self.inner.execute(request)?;

        if is_create {
            let mut state = self.state.lock().unwrap();
            if state.drop_next_create_response {
                state.drop_next_create_response = false;
                return Err(TransportError::Failed(
                    "connection reset after create".to_owned(),
                ));
            }
        }
        Ok(response)
    }
}

struct Fixture {
    server: MockServer,
    observer: Client,
    backend: LiveBookBackend,
    transport: FaultHandle,
}

impl Fixture {
    fn start(builder: MockServerBuilder) -> Self {
        let server = builder.start();
        let account_id = server.account_id();
        let book = server.with_account_mut(account_id.clone(), |account| {
            account.seed_address_book("Personal", true)
        });
        let backend = LiveBookBackend::new(&server, &book);
        backend.refresh();
        let transport = FaultHandle::default();
        let client = Client::builder()
            .transport(FaultTransport {
                inner: UreqTransport::default(),
                state: Arc::clone(&transport.0),
            })
            .connect(server.origin(), Credentials::none())
            .expect("connected");
        let sync = BookSync::new(client, account_id, book);
        // SAFETY: a live instance of `JmapBookBackend`.
        unsafe { (*backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
        let observer = Client::connect(server.origin(), Credentials::none()).unwrap();
        Self {
            server,
            observer,
            backend,
            transport,
        }
    }

    fn cards(&self) -> Vec<ContactCard> {
        self.observer
            .contact_cards(&self.server.account_id())
            .unwrap()
    }
}

#[test]
fn an_online_contact_create_succeeds_when_the_read_after_it_fails() {
    let fixture = Fixture::start(
        MockServer::builder()
            .terse_contact_create()
            .calls_in_request(1),
    );
    fixture.transport.set(|s| s.fail_get_status = Some(503));

    let (uid, note) = fixture
        .backend
        .create_contact(DORA)
        .expect("a landed online contact create must succeed even when ContactCard/get fails");

    let cards = fixture.cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(uid, cards[0].id.as_ref().unwrap().as_str());
    assert_eq!(note.as_deref(), Some("Lunch"));
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
    assert!(
        fixture
            .backend
            .cached_contact_vcard(&uid)
            .contains("FN:Dora Dean")
    );
}

#[test]
fn an_online_contact_create_survives_a_failed_load_after_a_concurrent_refresh() {
    let fixture = Fixture::start(MockServer::builder());
    let set = fixture
        .server
        .hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);

    let result = thread::scope(|scope| {
        let save = scope.spawn(|| fixture.backend.create_contact(DORA));
        set.wait_until_held(WAIT);
        fixture.backend.refresh();
        fixture.transport.set(|s| s.fail_get_status = Some(503));
        set.release();
        save.join().expect("save thread")
    });

    let (uid, note) =
        result.expect("a landed online contact create must survive a failed post-refresh load");
    let cards = fixture.cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(uid, cards[0].id.as_ref().unwrap().as_str());
    assert_eq!(note.as_deref(), Some("Lunch"));
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
}

#[test]
fn a_second_online_save_after_a_lost_create_answer_updates_the_first_card() {
    let fixture = Fixture::start(MockServer::builder());
    fixture
        .transport
        .set(|s| s.drop_next_create_response = true);

    let first = fixture.backend.create_contact(DORA);
    assert!(
        first.is_err(),
        "a lost create response must report an error: {first:?}"
    );
    assert_eq!(
        fixture.cards().len(),
        1,
        "the first click landed on the server"
    );

    let (uid, note) = fixture
        .backend
        .create_contact(DORA)
        .expect("second click on Save");

    let cards = fixture.cards();
    assert_eq!(
        cards.len(),
        1,
        "a second click on Save must not create a second contact"
    );
    assert_eq!(uid, cards[0].id.as_ref().unwrap().as_str());
    assert_eq!(note.as_deref(), Some("Lunch"));
}

/// The contact editor sends no `UID`, so EDS makes a new one for each click.
#[test]
fn a_second_click_in_the_contact_editor_finds_the_first_card() {
    let fixture = Fixture::start(MockServer::builder());
    fixture
        .transport
        .set(|s| s.drop_next_create_response = true);
    let dora = DORA.replace("UID:pas-id-68A2F1C400000001\r\n", "");
    assert!(fixture.backend.create_contact(&dora).is_err());
    // A different client changes the card before the second click.
    let first = fixture.cards().remove(0).id.expect("an id");
    let account_id = fixture.server.account_id();
    fixture.server.with_account_mut(account_id, |account| {
        account.contact_cards.transaction(|cards| {
            let mut card = cards.get(&first).expect("the card").clone();
            card.notes = None;
            cards.update(&first, card);
        });
    });

    let (uid, note) = fixture.backend.create_contact(&dora).expect("second click");

    assert_eq!(fixture.cards().len(), 1);
    assert_eq!(uid, first.as_str());
    assert_eq!(note, None, "the second click undid a change");

    // The first save is complete, so an equal contact is a new one.
    fixture
        .backend
        .create_contact(&dora)
        .expect("a third contact");
    assert_eq!(fixture.cards().len(), 2);
}

/// A different contact must not take the place of the one that got no answer.
#[test]
fn a_different_contact_after_a_lost_create_answer_is_a_new_card() {
    let fixture = Fixture::start(MockServer::builder());
    fixture
        .transport
        .set(|s| s.drop_next_create_response = true);
    let dora = DORA.replace("UID:pas-id-68A2F1C400000001\r\n", "");
    assert!(fixture.backend.create_contact(&dora).is_err());

    let other = dora.replace("Lunch", "Dinner");
    let (_, note) = fixture.backend.create_contact(&other).expect("saved");

    assert_eq!(note.as_deref(), Some("Dinner"));
    assert_eq!(fixture.cards().len(), 2);
}

#[test]
fn an_unreachable_online_contact_create_still_fails() {
    let fixture = Fixture::start(MockServer::builder());
    fixture.transport.set(|s| s.fail_set_status = Some(503));

    let err = fixture.backend.create_contact(DORA);
    assert!(err.is_err(), "unlanded create must fail: {err:?}");
    assert!(fixture.cards().is_empty());
    assert!(fixture.backend.cached_contacts().is_empty());
}
