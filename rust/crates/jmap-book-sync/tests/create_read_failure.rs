// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact create that landed on the server must not report an error when only
//! the read after it fails, and a create that did not land must still fail.

use std::sync::{Arc, Mutex};

use jmap_book_sync::{BookSync, SyncError};
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use serde_json::{Value, json};

const NEW_CONTACT: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:pas-id-68A2F1C400000000\r\n\
FN:Vera Oldenburg\r\n\
N:Oldenburg;Vera;;;\r\n\
EMAIL;TYPE=WORK:vera@example.com\r\n\
END:VCARD\r\n";

#[derive(Default)]
struct FaultState {
    fail_get_status: Option<u16>,
    fail_set_status: Option<u16>,
    fail_uid_query_status: Option<u16>,
    spoil_compound_get: bool,
    refuse_set: Option<&'static str>,
    omit_created_id: bool,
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

        if let Some(body) = &first_call {
            let call = &body["methodCalls"][0];
            let method = call[0].as_str().unwrap_or("");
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
            if method == "ContactCard/query"
                && call[1]["filter"]["uid"].is_string()
                && let Some(status) = state.fail_uid_query_status
            {
                return Ok(HttpResponse {
                    status,
                    content_type: Some("text/plain".to_owned()),
                    body: b"service unavailable".to_vec(),
                    final_url: request.url.to_owned(),
                });
            }
            if method == "ContactCard/set" {
                if let Some(status) = state.fail_set_status {
                    return Ok(HttpResponse {
                        status,
                        content_type: Some("text/plain".to_owned()),
                        body: b"service unavailable".to_vec(),
                        final_url: request.url.to_owned(),
                    });
                }
                if let Some(error_type) = state.refuse_set {
                    let answer = json!({
                        "methodResponses": [["ContactCard/set", {
                            "accountId": call[1]["accountId"],
                            "newState": "1",
                            "notCreated": {
                                "new": { "type": error_type, "description": "refused" }
                            }
                        }, call[2]]],
                        "sessionState": "1",
                    });
                    return Ok(HttpResponse {
                        status: 200,
                        content_type: Some("application/json".to_owned()),
                        body: serde_json::to_vec(&answer).unwrap(),
                        final_url: request.url.to_owned(),
                    });
                }
            }
        }

        let mut response = self.inner.execute(request)?;

        let (spoil_compound_get, omit_created_id) = {
            let state = self.state.lock().unwrap();
            (state.spoil_compound_get, state.omit_created_id)
        };
        if (spoil_compound_get || omit_created_id)
            && let Ok(mut parsed) = serde_json::from_slice::<Value>(&response.body)
        {
            if let Some(responses) = parsed["methodResponses"].as_array_mut() {
                for call in responses.iter_mut() {
                    if spoil_compound_get && call[0] == "ContactCard/get" {
                        let call_id = call[2].clone();
                        *call = json!(["error", { "type": "serverFail" }, call_id]);
                    }
                    if omit_created_id
                        && call[0] == "ContactCard/set"
                        && let Some(created) = call[1]["created"]["new"].as_object_mut()
                    {
                        created.remove("id");
                    }
                }
            }
            response.body = serde_json::to_vec(&parsed).unwrap();
        }
        Ok(response)
    }
}

struct Fixture {
    server: MockServer,
    observer: Client,
    sync: BookSync,
    book_id: Id,
    transport: FaultHandle,
}

impl Fixture {
    fn start(builder: MockServerBuilder) -> Self {
        let server = builder.start();
        let account_id = server.account_id();
        let book_id = server.with_account_mut(account_id.clone(), |account| {
            account.seed_address_book("Personal", true)
        });
        let transport = FaultHandle::default();
        let client = Client::builder()
            .transport(FaultTransport {
                inner: UreqTransport::default(),
                state: Arc::clone(&transport.0),
            })
            .connect(server.origin(), Credentials::none())
            .unwrap();
        let observer = Client::connect(server.origin(), Credentials::none()).unwrap();
        Self {
            sync: BookSync::new(client, account_id, book_id.clone()),
            server,
            observer,
            book_id,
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
fn a_failed_read_after_a_contact_create_still_succeeds_and_returns_the_server_id() {
    let fixture = Fixture::start(
        MockServer::builder()
            .terse_contact_create()
            .calls_in_request(1),
    );
    fixture.transport.set(|s| s.fail_get_status = Some(503));

    let saved = fixture
        .sync
        .save_contact(NEW_CONTACT, None)
        .expect("a landed create must not fail when only the read after it fails");

    let cards = fixture.cards();
    assert_eq!(cards.len(), 1, "server must hold exactly one card");
    assert_eq!(
        saved.uid,
        cards[0].id.as_ref().unwrap().as_str(),
        "returned uid must match the server id"
    );
    assert!(saved.vcard.contains("FN:Vera Oldenburg"), "{}", saved.vcard);
    assert!(saved.vcard.contains("vera@example.com"), "{}", saved.vcard);

    // Once reads work again, editing the returned card updates the same card.
    fixture.transport.set(|s| s.fail_get_status = None);
    let edited = saved
        .vcard
        .replace("vera@example.com", "vera.new@example.com");
    let updated = fixture
        .sync
        .save_contact(&edited, Some(&saved.uid))
        .expect("edit after recovered read");
    assert_eq!(updated.uid, saved.uid);
    assert!(updated.vcard.contains("vera.new@example.com"));
    assert_eq!(fixture.cards().len(), 1);
}

#[test]
fn a_failed_read_after_a_compound_contact_create_still_succeeds() {
    let fixture = Fixture::start(MockServer::builder().terse_contact_create());
    fixture.transport.set(|s| {
        s.spoil_compound_get = true;
        s.fail_get_status = Some(503);
    });

    let saved = fixture
        .sync
        .save_contact(NEW_CONTACT, None)
        .expect("a landed compound create must not fail when both reads fail");

    let cards = fixture.cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(saved.uid, cards[0].id.as_ref().unwrap().as_str());
    assert!(saved.vcard.contains("FN:Vera Oldenburg"), "{}", saved.vcard);
}

#[test]
fn a_failed_member_lookup_during_post_create_render_still_succeeds_for_a_contact_list() {
    let fixture = Fixture::start(MockServer::builder());
    let alice = ContactCard::simple(fixture.book_id.clone(), "Alice Alder", "alice@example.com")
        .with_uid("alice-uid-1");
    let alice_id = fixture
        .observer
        .contact_create(&fixture.server.account_id(), &alice)
        .unwrap()
        .id
        .unwrap();

    let list_vcard = format!(
        "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:pas-id-list-1\r\n\
FN:Team\r\n\
X-EVOLUTION-FILE-AS:Team\r\n\
X-EVOLUTION-LIST:TRUE\r\n\
EMAIL;X-EVOLUTION-DEST-CONTACT-UID={alice_id};X-EVOLUTION-DEST-EMAIL-NUM=0:alice@example.com\r\n\
END:VCARD\r\n"
    );

    // Fail the ContactCard/query that resolve_member_ids sends while rendering the created list.
    fixture
        .transport
        .set(|s| s.fail_uid_query_status = Some(503));

    let saved = fixture
        .sync
        .save_contact(&list_vcard, None)
        .expect("a landed list create must not fail when post-create member render fails");

    let cards = fixture.cards();
    assert_eq!(cards.len(), 2, "Alice plus one contact list");
    assert!(
        saved
            .vcard
            .contains(&format!("X-EVOLUTION-DEST-CONTACT-UID={alice_id}")),
        "rendered fallback list must keep the member id: {}",
        saved.vcard
    );
}

#[test]
fn a_contact_create_that_did_not_land_still_reports_an_error() {
    // 1. Server unreachable (HTTP 503 on ContactCard/set).
    let fixture = Fixture::start(MockServer::builder());
    fixture.transport.set(|s| s.fail_set_status = Some(503));
    let err = fixture.sync.save_contact(NEW_CONTACT, None);
    assert!(err.is_err(), "HTTP 503 on create must fail: {err:?}");
    assert!(fixture.cards().is_empty());

    // 2. Server refuses the create with notCreated.
    let fixture = Fixture::start(MockServer::builder());
    fixture
        .transport
        .set(|s| s.refuse_set = Some("invalidProperties"));
    let err = fixture.sync.save_contact(NEW_CONTACT, None);
    assert!(err.is_err(), "notCreated must fail: {err:?}");
    assert!(fixture.cards().is_empty());

    // 3. Protocol error: created entry omits the server id.
    let fixture = Fixture::start(MockServer::builder());
    fixture.transport.set(|s| s.omit_created_id = true);
    let err = fixture.sync.save_contact(NEW_CONTACT, None);
    assert!(
        matches!(err, Err(SyncError::Client(jmap_client::Error::Protocol(_)))),
        "created without id must fail as protocol error: {err:?}"
    );
}
