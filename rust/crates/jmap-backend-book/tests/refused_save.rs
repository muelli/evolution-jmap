// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The upload of a contact that the user saved offline and that the server refuses.
//!
//! EDS stops the upload at an error that it does not know, and then asks for no
//! changes. It removes the contact from the cache at an error that it knows. A
//! refused save must do neither: the edit of the user stays, and waits.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use common::live::LiveBookBackend;
use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_IS_ONLINE, E_CONFLICT_RESOLUTION_KEEP_LOCAL,
    E_OFFLINE_STATE_LOCALLY_CREATED, E_OFFLINE_STATE_LOCALLY_DELETED,
    E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED, E_OFFLINE_STATE_UNKNOWN,
    E_SOURCE_EXTENSION_AUTHENTICATION, EBookBackend, EBookBackendSync, ECacheOfflineFlag,
    EOfflineState, e_backend_get_source, e_backend_set_online,
    e_book_backend_schedule_custom_operation, e_book_backend_sync_remove_contacts,
    e_book_cache_put_contact, e_book_cache_remove_contact, e_book_meta_backend_save_contact_sync,
    e_book_meta_backend_schedule_refresh, e_book_meta_backend_set_sync_tag,
    e_cache_clear_offline_changes, e_cache_dup_key, e_cache_get_offline_state, e_cache_set_key,
    e_cache_sqlite_exec, e_source_authentication_set_port, e_source_get_extension,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, g_error_free, g_free, g_slist_free_full, gchar, gpointer};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_backend_book::marshal;
use jmap_backend_core::deleted_creates;
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::refused_uploads::{self, Pending};
use jmap_book_sync::{BookSync, edit_base};
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use serde_json::{Value, json};

/// The server refuses each card with this text.
const BAD: &str = "badword";

/// The error notices of all backends in this process: the backend and the text.
static NOTICES: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

/// Takes the place of the EDS function, which needs a client on D-Bus.
#[unsafe(no_mangle)]
unsafe extern "C" fn e_book_backend_notify_error(
    backend: *mut EBookBackend,
    message: *const gchar,
) {
    // SAFETY: the caller gives a NUL-terminated string.
    let message = unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned();
    NOTICES.lock().unwrap().push((backend as usize, message));
}

/// The answer of the server to a create or an update with the text `BAD`.
#[derive(Clone, Default)]
struct Refusal(Arc<Mutex<Refused>>);

#[derive(Default)]
struct Refused {
    /// The type and the description of the `SetError`.
    error: Option<(&'static str, &'static str)>,
    /// How often the server gave the error.
    answers: usize,
    /// Whether the server gives HTTP 503 in place of the `SetError`.
    unavailable: bool,
    /// Whether the server makes a new contact, but its answer does not arrive.
    lose_create_answers: bool,
    /// Whether the server obeys an update, but its answer does not arrive.
    lose_update_answers: bool,
    /// Whether each `ContactCard/get` gets an answer about no contact.
    unusable_reads: bool,
    /// Whether the server gives HTTP 503 to each request.
    down: bool,
    /// Whether the server gives HTTP 503 to each request for changes.
    no_changes: bool,
    /// The method error for each search by uid.
    search_error: Option<&'static str>,
    /// The HTTP status of each search by uid.
    search_status: Option<u16>,
    /// How long each create takes to reach the server.
    create_delay: Duration,
    /// Whether the server refuses each deletion.
    deletes: bool,
    /// How often the client looked for a contact with a given `uid`.
    uid_queries: usize,
    /// The number of `ContactCard/set` requests.
    sets: usize,
    /// Whether the server refuses each vendor property, as Stalwart does.
    no_vendor_properties: bool,
}

impl Refusal {
    fn refuse(&self, error_type: &'static str, description: &'static str) {
        self.0.lock().unwrap().error = Some((error_type, description));
    }

    fn be_unavailable(&self) {
        self.refuse("forbidden", "");
        self.0.lock().unwrap().unavailable = true;
    }

    fn lose_create_answers(&self, on: bool) {
        self.0.lock().unwrap().lose_create_answers = on;
    }

    fn be_down(&self, on: bool) {
        self.0.lock().unwrap().down = on;
    }

    fn answers(&self) -> usize {
        self.0.lock().unwrap().answers
    }

    fn answer(&self, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        let request: Value = serde_json::from_slice(body).ok()?;
        let call = &request["methodCalls"][0];
        let mut refused = self.0.lock().unwrap();
        if refused.down || (refused.no_changes && call[0] == "ContactCard/changes") {
            return Some((503, Vec::new()));
        }
        if call[0] == "ContactCard/query" && call[1]["filter"].to_string().contains("\"uid\"") {
            if let Some(status) = refused.search_status {
                return Some((status, Vec::new()));
            }
            if let Some(error) = refused.search_error {
                let answer = json!({
                    "methodResponses": [["error", { "type": error }, call[2]]],
                    "sessionState": "1",
                });
                return Some((200, serde_json::to_vec(&answer).ok()?));
            }
        }
        if call[0] == "ContactCard/query" && call[1]["filter"]["uid"].is_string() {
            refused.uid_queries += 1;
        }
        if call[0] == "ContactCard/get" && refused.unusable_reads {
            let answer = json!({
                "methodResponses": [["ContactCard/get", {
                    "accountId": call[1]["accountId"],
                    "state": "1",
                    "list": [],
                    "notFound": [],
                }, call[2]]],
                "sessionState": "1",
            });
            return Some((200, serde_json::to_vec(&answer).ok()?));
        }
        if call[0] == "ContactCard/set" {
            refused.sets += 1;
        }
        if refused.no_vendor_properties
            && call[0] == "ContactCard/set"
            && let Some(answer) = refuse_a_vendor_property(call)
        {
            return Some((200, serde_json::to_vec(&answer).ok()?));
        }
        let (error_type, description) = refused.error?;
        if call[0] != "ContactCard/set" {
            return None;
        }
        let destroyed = call[1]["destroy"][0].as_str().filter(|_| refused.deletes);
        let (kind, key) = if let Some(id) = destroyed {
            ("notDestroyed", id)
        } else {
            let (kind, objects) = [("notCreated", "create"), ("notUpdated", "update")]
                .into_iter()
                .find_map(|(kind, name)| Some((kind, call[1][name].as_object()?)))?;
            let (key, _) = objects
                .iter()
                .find(|(_, object)| object.to_string().contains(BAD))?;
            (kind, key.as_str())
        };
        refused.answers += 1;
        if refused.unavailable {
            return Some((503, Vec::new()));
        }
        let error = json!({ "type": error_type, "description": description });
        let answer = json!({
            "methodResponses": [["ContactCard/set", {
                "accountId": call[1]["accountId"],
                "newState": "1",
                kind: { key: error },
            }, call[2]]],
            "sessionState": "1",
        });
        Some((200, serde_json::to_vec(&answer).ok()?))
    }
}

/// The answer to a write with a vendor property. It names one of them.
fn refuse_a_vendor_property(call: &Value) -> Option<Value> {
    [("notCreated", "create"), ("notUpdated", "update")]
        .into_iter()
        .find_map(|(kind, name)| {
            let (key, object) = call[1][name].as_object()?.iter().next()?;
            let property = object.as_object()?.keys().find(|name| name.contains(':'))?;
            let property = property.split('/').next()?;
            let error = json!({ "type": "invalidProperties", "properties": [property] });
            Some(json!({
                "methodResponses": [["ContactCard/set", {
                    "accountId": call[1]["accountId"],
                    "newState": "1",
                    kind: { key: error },
                }, call[2]]],
                "sessionState": "1",
            }))
        })
}

/// Takes the objects out of each `/get` that is in the request of a write.
fn empty_the_reads(body: &mut Vec<u8>) {
    let Ok(mut answer) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    for call in answer["methodResponses"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        if call[0] == "ContactCard/get" {
            call[1]["list"] = json!([]);
        }
    }
    *body = serde_json::to_vec(&answer).unwrap();
}

struct RefusingTransport {
    inner: UreqTransport,
    refusal: Refusal,
}

impl Transport for RefusingTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        if let (HttpMethod::Post, Some(body)) = (request.method, request.body)
            && let Some((status, body)) = self.refusal.answer(body)
        {
            return Ok(HttpResponse {
                status,
                content_type: Some("application/json".to_owned()),
                body,
                final_url: request.url.to_owned(),
            });
        }
        let body = request
            .body
            .and_then(|body| serde_json::from_slice::<Value>(body).ok())
            .unwrap_or_default();
        let set = &body["methodCalls"][0][1];
        let (creates, updates) = (set["create"].is_object(), set["update"].is_object());
        if creates {
            let delay = self.refusal.0.lock().unwrap().create_delay;
            thread::sleep(delay);
        }
        let mut response = self.inner.execute(request)?;
        if self.refusal.0.lock().unwrap().unusable_reads {
            empty_the_reads(&mut response.body);
        }
        let refused = self.refusal.0.lock().unwrap();
        if (creates && refused.lose_create_answers) || (updates && refused.lose_update_answers) {
            return Err(TransportError::Failed("connection reset".to_owned()));
        }
        Ok(response)
    }
}

/// Runs the default main context in one thread, as the main loop of the factory.
fn run_main_loop() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        thread::spawn(|| {
            loop {
                // SAFETY: NULL is the default main context.
                unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GTRUE) };
            }
        });
    });
}

unsafe extern "C" fn tell_the_test(
    _backend: *mut EBookBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // SAFETY: `user_data` is the boxed sender that `upload_and_refresh` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
}

struct Fixture {
    server: MockServer,
    client: Client,
    book_id: Id,
    backend: LiveBookBackend,
    refusal: Refusal,
}

impl Fixture {
    fn start() -> Self {
        run_main_loop();
        let server = MockServer::builder().start();
        let book_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_address_book("Personal", true)
        });
        let backend = LiveBookBackend::new(&server, &book_id);
        // An earlier backend of this process can have had the same address.
        let address = backend.raw as usize;
        NOTICES.lock().unwrap().retain(|(of, _)| *of != address);
        let fixture = Self {
            client: Client::connect(server.origin(), Credentials::none()).expect("client connect"),
            server,
            book_id,
            backend,
            refusal: Refusal::default(),
        };
        fixture.connect();
        fixture
    }

    /// Gives the backend a connection through the refusing transport.
    fn connect(&self) {
        let client = Client::builder()
            .transport(RefusingTransport {
                inner: UreqTransport::default(),
                refusal: self.refusal.clone(),
            })
            .connect(self.server.origin(), Credentials::none())
            .expect("client connect");
        let sync = BookSync::new(client, self.server.account_id(), self.book_id.clone());
        // SAFETY: a live instance of `JmapBookBackend`.
        unsafe { (*self.backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
    }

    fn add_contact(&self, name: &str) -> Id {
        let card = ContactCard::simple(self.book_id.clone(), name, "a@example.com");
        self.client
            .contact_create(&self.server.account_id(), &card)
            .expect("the server made the card")
            .id
            .expect("the server gave an id")
    }

    /// The JSON text of each card on the server.
    fn cards_on_the_server(&self) -> Vec<String> {
        self.client
            .contact_cards(&self.server.account_id())
            .expect("the server answers")
            .iter()
            .map(|card| serde_json::to_string(card).unwrap())
            .collect()
    }

    /// Whether one card on the server has all of `texts`.
    fn server_has(&self, texts: &[&str]) -> bool {
        self.cards_on_the_server()
            .iter()
            .any(|card| texts.iter().all(|text| card.contains(text)))
    }

    /// Saves `vcard` as EDS does it for the user with no connection.
    fn save_offline(&self, vcard: &str, extra: Option<&str>) {
        self.put(vcard, extra, E_CACHE_IS_OFFLINE);
    }

    fn put(&self, vcard: &str, extra: Option<&str>, flag: ECacheOfflineFlag) {
        let contact = marshal::contact_from_vcard(vcard);
        assert!(!contact.is_null(), "not a vCard: {vcard}");
        let extra = extra.map(|extra| CString::new(extra).unwrap());
        // SAFETY: a live cache, a contact that this function owns, and a string or NULL.
        let ok = unsafe {
            let ok = e_book_cache_put_contact(
                self.backend.cache,
                contact,
                extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr()),
                0,
                flag,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            marshal::contact_unref(contact);
            ok
        };
        assert_eq!(ok, GTRUE);
    }

    /// The cached vCard of `id` with one more line.
    fn with_line(&self, id: &str, line: &str) -> String {
        let vcard = self.backend.cached_contact_vcard(id);
        vcard.replace("END:VCARD", &format!("{line}\r\nEND:VCARD"))
    }

    fn edit_offline(&self, id: &Id, line: &str) {
        let extra = self.backend.cached_extra(id.as_str());
        self.save_offline(&self.with_line(id.as_str(), line), extra.as_deref());
        assert_eq!(
            self.offline_state(id.as_str()),
            E_OFFLINE_STATE_LOCALLY_MODIFIED
        );
    }

    fn delete_offline(&self, id: &Id) {
        let uid = CString::new(id.as_str()).unwrap();
        // SAFETY: a live cache and a NUL-terminated string.
        let ok = unsafe {
            e_book_cache_remove_contact(
                self.backend.cache,
                uid.as_ptr(),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(ok, GTRUE);
        assert_eq!(
            self.offline_state(id.as_str()),
            E_OFFLINE_STATE_LOCALLY_DELETED
        );
    }

    /// Adds a contact offline that the server refuses, and gives its local uid.
    fn create_offline(&self) -> &'static str {
        self.create_offline_as("local-1")
    }

    fn create_offline_as(&self, uid: &'static str) -> &'static str {
        self.save_offline(
            &format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Dora Dean\r\nN:Dean;Dora;;;\r\nNOTE:{BAD}\r\nEND:VCARD\r\n"
            ),
            None,
        );
        assert_eq!(self.offline_state(uid), E_OFFLINE_STATE_LOCALLY_CREATED);
        uid
    }

    /// The one card of Dora on the server.
    fn only_dora(&self) -> String {
        let mut cards = self.cards_on_the_server();
        cards.retain(|card| card.contains("Dora Dean"));
        assert_eq!(cards.len(), 1, "{cards:#?}");
        cards.remove(0)
    }

    fn offline_state(&self, uid: &str) -> EOfflineState {
        let uid = CString::new(uid).unwrap();
        // SAFETY: a live cache and a NUL-terminated string.
        unsafe {
            e_cache_get_offline_state(
                self.backend.cache.cast(),
                uid.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        }
    }

    /// Makes the next refresh list the whole address book.
    fn forget_the_sync_tag(&self) {
        // SAFETY: a live backend; NULL removes the tag.
        unsafe { e_book_meta_backend_set_sync_tag(self.backend.raw, ptr::null()) };
    }

    fn cached(&self, uid: &str) -> String {
        self.backend
            .try_cached_contact_vcard(uid)
            .unwrap_or_default()
    }

    /// Runs the refresh of EDS that first uploads the offline changes, to its end.
    fn upload_and_refresh(&self) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        // SAFETY: a live backend. The operation after the refresh takes the box one time.
        unsafe {
            e_book_meta_backend_schedule_refresh(self.backend.raw);
            e_book_backend_schedule_custom_operation(
                self.backend.raw.cast(),
                ptr::null_mut(),
                Some(tell_the_test),
                Box::into_raw(Box::new(done_tx)).cast(),
                None,
            );
        }
        done_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the refresh ended");
    }

    fn notices(&self) -> Vec<String> {
        let backend = self.backend.raw as usize;
        let notices = NOTICES.lock().unwrap();
        notices
            .iter()
            .filter(|(of, _)| *of == backend)
            .map(|(_, message)| message.clone())
            .collect()
    }
}

const NOTICE_OF_ALICE: &str = "The server did not accept the contact “Alice Adams”, so your change is only on this computer: the word is not permitted";

/// Edits Alice and Bob offline and adds Carol on the server. The server refuses the edit of Alice.
fn refused_with_other_changes() -> (Fixture, [Id; 3]) {
    let fixture = Fixture::start();
    let alice = fixture.add_contact("Alice Adams");
    let bob = fixture.add_contact("Bob Brown");
    fixture.upload_and_refresh();
    fixture.edit_offline(&alice, &format!("NOTE:{BAD}"));
    fixture.edit_offline(&bob, "NOTE:goodword");
    let carol = fixture.add_contact("Carol Clark");
    fixture
        .refusal
        .refuse("invalidProperties", "the word is \u{202e}not permitted");
    (fixture, [alice, bob, carol])
}

fn assert_the_edit_of_alice_waits(fixture: &Fixture, alice: &Id) {
    assert!(
        fixture.cached(alice.as_str()).contains(BAD),
        "the edit of the user is lost"
    );
    assert_eq!(
        fixture.offline_state(alice.as_str()),
        E_OFFLINE_STATE_LOCALLY_MODIFIED
    );
    assert!(!fixture.server_has(&[BAD]));
}

/// The upload lands, but the request for the changes after it fails.
#[test]
fn an_uploaded_contact_that_another_client_deletes_before_the_next_refresh_goes() {
    let fixture = Fixture::start();
    fixture.upload_and_refresh();
    let dora = fixture.create_offline();
    fixture.refusal.0.lock().unwrap().no_changes = true;
    fixture.upload_and_refresh();

    let account_id = fixture.server.account_id();
    let id = fixture.client.contact_cards(&account_id).unwrap()[0]
        .id
        .clone();
    let id = id.expect("a card has an id");
    assert_eq!(fixture.cached(dora), "");
    assert!(fixture.cached(id.as_str()).contains("Dora Dean"));
    fixture.client.contact_destroy(&account_id, &id).unwrap();
    fixture.refusal.0.lock().unwrap().no_changes = false;
    fixture.upload_and_refresh();

    assert_eq!(fixture.cached(id.as_str()), "");
}

#[test]
fn a_refused_offline_edit_waits_and_does_not_stop_the_other_changes() {
    let (fixture, [alice, bob, carol]) = refused_with_other_changes();

    fixture.upload_and_refresh();

    assert_the_edit_of_alice_waits(&fixture, &alice);
    assert!(
        fixture.server_has(&["Bob Brown", "goodword"]),
        "Bob was not uploaded"
    );
    assert_eq!(fixture.offline_state(bob.as_str()), E_OFFLINE_STATE_SYNCED);
    assert!(
        fixture.cached(carol.as_str()).contains("Carol Clark"),
        "the refresh did not bring Carol"
    );
    assert_eq!(fixture.notices(), [NOTICE_OF_ALICE]);

    // The next upload tries the edit again, and the user gets no second notice.
    let answers = fixture.refusal.answers();
    fixture.upload_and_refresh();
    assert!(fixture.refusal.answers() > answers, "no second try");
    assert_the_edit_of_alice_waits(&fixture, &alice);
    assert_eq!(fixture.notices(), [NOTICE_OF_ALICE]);
}

#[test]
fn a_refused_offline_edit_goes_to_the_server_when_the_server_takes_it() {
    let (fixture, [alice, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();
    fixture.refusal.0.lock().unwrap().error = None;

    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Alice Adams", BAD]));
    fixture.upload_and_refresh();
    assert_eq!(
        fixture.offline_state(alice.as_str()),
        E_OFFLINE_STATE_SYNCED
    );
}

#[test]
fn a_new_reason_gives_a_new_notice() {
    let (fixture, _) = refused_with_other_changes();
    fixture.upload_and_refresh();
    fixture.refusal.refuse("overQuota", "the server is full");

    fixture.upload_and_refresh();

    let second = NOTICE_OF_ALICE.replace("the word is not permitted", "the server is full");
    assert_eq!(fixture.notices(), [NOTICE_OF_ALICE, second.as_str()]);
}

#[test]
fn a_refused_offline_edit_survives_a_full_listing_of_the_same_server_copy() {
    let (fixture, [alice, ..]) = refused_with_other_changes();
    fixture.forget_the_sync_tag();

    fixture.upload_and_refresh();
    assert_the_edit_of_alice_waits(&fixture, &alice);

    fixture.forget_the_sync_tag();
    fixture.backend.refresh();
    assert_the_edit_of_alice_waits(&fixture, &alice);
}

#[test]
fn a_newer_server_copy_replaces_a_refused_offline_edit() {
    for full_listing in [false, true] {
        let (fixture, [alice, ..]) = refused_with_other_changes();
        fixture.upload_and_refresh();
        // A different property, so that the upload still sends the refused note.
        let patch = json!({ "nicknames": { "n": { "name": "Ally" } } });
        fixture
            .client
            .contact_update(&fixture.server.account_id(), &alice, patch)
            .expect("the server took the change");
        if full_listing {
            fixture.forget_the_sync_tag();
        }

        for _ in 0..2 {
            fixture.upload_and_refresh();
            let cached = fixture.cached(alice.as_str());
            assert!(cached.contains("Ally"), "full listing: {full_listing}");
            assert!(!cached.contains(BAD), "full listing: {full_listing}");
            assert_eq!(
                fixture.offline_state(alice.as_str()),
                E_OFFLINE_STATE_SYNCED
            );
        }
        assert_eq!(fixture.notices(), [NOTICE_OF_ALICE]);

        // The wait ended, so a new refused edit gives a new notice.
        fixture.edit_offline(&alice, &format!("NOTE:{BAD}"));
        fixture.upload_and_refresh();
        assert_the_edit_of_alice_waits(&fixture, &alice);
        assert_eq!(fixture.notices(), [NOTICE_OF_ALICE, NOTICE_OF_ALICE]);
    }
}

#[test]
fn a_refused_offline_create_waits_and_does_not_stop_the_other_changes() {
    let (fixture, [_, _, carol]) = refused_with_other_changes();
    let dora = fixture.create_offline();

    for full_listing in [false, false, true] {
        if full_listing {
            fixture.forget_the_sync_tag();
        }
        fixture.upload_and_refresh();

        assert!(fixture.cached(dora).contains(BAD), "the contact is lost");
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_LOCALLY_CREATED);
        assert!(!fixture.server_has(&["Dora Dean"]));
        assert!(fixture.server_has(&["Bob Brown", "goodword"]));
        assert!(fixture.cached(carol.as_str()).contains("Carol Clark"));
        assert_eq!(
            fixture
                .notices()
                .iter()
                .filter(|notice| notice.contains("“Dora Dean”"))
                .count(),
            1
        );
    }
}

#[test]
fn an_offline_edit_with_a_picture_that_is_too_large_stays_in_the_cache() {
    let fixture = Fixture::start();
    let alice = fixture.add_contact("Alice Adams");
    fixture.upload_and_refresh();
    let picture = "QUFB".repeat(4_000);
    fixture.edit_offline(
        &alice,
        &format!("PHOTO;ENCODING=b;TYPE=JPEG:{picture}\r\nNOTE:{BAD}"),
    );
    let carol = fixture.add_contact("Carol Clark");
    fixture.refusal.refuse("tooLarge", "");

    fixture.upload_and_refresh();

    assert_the_edit_of_alice_waits(&fixture, &alice);
    assert!(fixture.cached(alice.as_str()).contains("PHOTO"));
    assert!(fixture.cached(carol.as_str()).contains("Carol Clark"));
    let notices = fixture.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("picture this large"), "{notices:?}");
}

#[test]
fn an_offline_edit_that_the_server_can_take_later_stops_the_upload_and_waits() {
    for unavailable in [false, true] {
        let (fixture, [alice, _, carol]) = refused_with_other_changes();
        if unavailable {
            fixture.refusal.be_unavailable();
        } else {
            fixture.refusal.refuse("rateLimit", "slow down");
        }

        fixture.upload_and_refresh();

        assert_the_edit_of_alice_waits(&fixture, &alice);
        assert_eq!(
            fixture.offline_state(carol.as_str()),
            E_OFFLINE_STATE_UNKNOWN
        );
        // EDS itself reports the refresh that failed.
        let notices = fixture.notices();
        assert!(
            !notices
                .iter()
                .any(|notice| notice.contains("only on this computer")),
            "{notices:?}"
        );
    }
}

#[test]
fn a_refused_save_with_a_connection_gives_the_error_to_the_client() {
    let (fixture, [alice, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();

    // The contact still waits for an upload, but this save comes from a client.
    let vcard = fixture.with_line(alice.as_str(), "NICKNAME:Al");
    let error = fixture.backend.modify_contact(&vcard).unwrap_err();

    assert!(error.contains("the word is not permitted"), "{error}");
    assert_the_edit_of_alice_waits(&fixture, &alice);
    assert_eq!(fixture.notices(), [NOTICE_OF_ALICE]);
}

#[test]
fn a_corrected_save_with_a_connection_ends_the_wait() {
    let (fixture, [alice, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();

    let vcard = fixture.cached(alice.as_str()).replace(BAD, "corrected");
    fixture.backend.modify_contact(&vcard).expect("the save");

    for _ in 0..2 {
        assert!(fixture.server_has(&["Alice Adams", "corrected"]));
        assert_eq!(
            fixture.offline_state(alice.as_str()),
            E_OFFLINE_STATE_SYNCED
        );
        fixture.upload_and_refresh();
    }
}

#[test]
fn a_corrected_save_of_a_refused_create_makes_one_contact_on_the_server() {
    let (fixture, _) = refused_with_other_changes();
    let dora = fixture.create_offline();
    fixture.upload_and_refresh();

    let vcard = fixture.cached(dora).replace(BAD, "corrected");
    fixture.backend.modify_contact(&vcard).expect("the save");
    fixture.upload_and_refresh();

    let cards = fixture.cards_on_the_server();
    let doras: Vec<_> = cards
        .iter()
        .filter(|card| card.contains("Dora Dean"))
        .collect();
    assert_eq!(doras.len(), 1, "{doras:?}");
    assert!(doras[0].contains("corrected"));
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
    let cached = fixture.backend.cached_contacts();
    assert_eq!(
        cached
            .values()
            .filter(|vcard| vcard.contains("Dora Dean"))
            .count(),
        1
    );
}

/// EDS marked the row as synchronised, and Evolution stopped before the backend corrected it.
#[test]
fn a_refused_create_still_waits_when_evolution_stops_at_the_end_of_the_upload() {
    let (fixture, _) = refused_with_other_changes();
    let dora = fixture.create_offline();
    // SAFETY: a live cache.
    unsafe {
        let cache = fixture.backend.cache.cast();
        let is_new = refused_uploads::note(cache, dora, Pending::Created, "locked");
        assert_eq!(is_new, Some(true));
        let ok = e_cache_clear_offline_changes(cache, ptr::null_mut(), ptr::null_mut());
        assert_eq!(ok, GTRUE);
    }
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_SYNCED);

    // The next offline edit of the row makes it "modified", but the server never had it.
    let vcard = fixture.cached(dora).replace(BAD, "corrected");
    fixture.save_offline(&vcard, None);
    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Dora Dean", "corrected"]));
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
}

/// The upload stopped at another contact after the refusal, so no refresh followed.
#[test]
fn a_save_after_an_upload_that_stopped_ends_the_wait() {
    let (fixture, [alice, ..]) = refused_with_other_changes();
    // SAFETY: a live cache.
    let is_new = unsafe {
        let cache = fixture.backend.cache.cast();
        refused_uploads::note(cache, alice.as_str(), Pending::Modified, "locked")
    };
    assert_eq!(is_new, Some(true));

    let vcard = fixture.cached(alice.as_str()).replace(BAD, "corrected");
    fixture.backend.modify_contact(&vcard).expect("the save");
    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Alice Adams", "corrected"]));
    assert_eq!(
        fixture.offline_state(alice.as_str()),
        E_OFFLINE_STATE_SYNCED
    );
}

#[test]
fn an_offline_edit_of_a_contact_that_another_client_deleted_does_not_stop_the_upload() {
    for full_listing in [false, true] {
        let (fixture, [alice, bob, carol]) = refused_with_other_changes();
        fixture
            .client
            .contact_destroy(&fixture.server.account_id(), &alice)
            .expect("the server deleted the card");
        if full_listing {
            fixture.forget_the_sync_tag();
        }

        // A client gets the error, and its earlier edit stays.
        let vcard = fixture.with_line(alice.as_str(), "NICKNAME:Al");
        let error = fixture.backend.modify_contact(&vcard).unwrap_err();
        assert!(error.contains("no contact"), "{error}");
        assert_the_edit_of_alice_waits(&fixture, &alice);
        assert!(fixture.notices().is_empty());

        fixture.upload_and_refresh();

        assert_eq!(
            fixture.offline_state(alice.as_str()),
            E_OFFLINE_STATE_UNKNOWN
        );
        assert_eq!(fixture.offline_state(bob.as_str()), E_OFFLINE_STATE_SYNCED);
        assert!(fixture.server_has(&["Bob Brown", "goodword"]));
        assert!(fixture.cached(carol.as_str()).contains("Carol Clark"));
        assert_eq!(
            fixture.notices(),
            [
                "The contact “Alice Adams” was deleted on the server, so your change to it was not saved"
            ]
        );
    }
}

/// The editor was open while the server got more versions than the cache keeps.
#[test]
fn an_offline_edit_of_a_version_that_the_cache_does_not_keep_waits() {
    let (fixture, [alice, bob, carol]) = refused_with_other_changes();
    let vcard: String = fixture
        .cached(alice.as_str())
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("X-JMAP-BASE"))
        .collect();
    let vcard = vcard.replace("END:VCARD", "X-JMAP-BASE:0123\r\nEND:VCARD");
    let extra = fixture.backend.cached_extra(alice.as_str());
    fixture.save_offline(&vcard, extra.as_deref());

    for _ in 0..2 {
        fixture.upload_and_refresh();

        assert_the_edit_of_alice_waits(&fixture, &alice);
        assert_eq!(fixture.offline_state(bob.as_str()), E_OFFLINE_STATE_SYNCED);
        assert!(fixture.cached(carol.as_str()).contains("Carol Clark"));
        let notices = fixture.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("only on this computer"), "{notices:?}");
    }
}

/// A client saved the contact while an upload sent the earlier edit.
#[test]
fn a_refusal_after_a_successful_save_does_not_mark_the_server_copy_as_an_edit() {
    let (fixture, [alice, ..]) = refused_with_other_changes();
    let vcard = fixture.cached(alice.as_str()).replace(BAD, "corrected");
    fixture.backend.modify_contact(&vcard).expect("the save");

    // SAFETY: a live cache.
    let tell = unsafe {
        let cache = fixture.backend.cache.cast();
        refused_uploads::note(cache, alice.as_str(), Pending::Modified, "late")
    };
    fixture.backend.refresh();

    assert_eq!(tell, Some(false));
    assert_eq!(
        fixture.offline_state(alice.as_str()),
        E_OFFLINE_STATE_SYNCED
    );
}

type Fault = fn(&mut Refused) -> &mut bool;

/// The server makes the contact, but the client gets no usable answer.
const FAULTS_AFTER_A_CREATE: [Fault; 2] = [
    |server| &mut server.lose_create_answers,
    |server| &mut server.unusable_reads,
];

/// A `UID` that EDS makes, and one of an imported contact.
const LOCAL_UIDS: [&str; 2] = ["0123456789abcdef0123456789abcdef01234567", "imported-1"];

#[test]
fn an_offline_contact_gets_one_card_when_the_answer_to_its_create_is_lost() {
    for (fault, uid) in FAULTS_AFTER_A_CREATE
        .into_iter()
        .flat_map(|fault| LOCAL_UIDS.map(|uid| (fault, uid)))
    {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(uid);
        *fault(&mut fixture.refusal.0.lock().unwrap()) = true;
        for _ in 0..3 {
            fixture.upload_and_refresh();
            fixture.only_dora();
        }
        *fault(&mut fixture.refusal.0.lock().unwrap()) = false;

        fixture.upload_and_refresh();

        fixture.only_dora();
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
        assert_eq!(fixture.backend.cached_contacts().len(), 1);
        // SAFETY: a live cache and a NUL-terminated string.
        let note = unsafe {
            let key = CString::new(format!("jmap-create-attempt:{dora}")).unwrap();
            take_string(e_cache_dup_key(
                fixture.backend.cache.cast(),
                key.as_ptr(),
                ptr::null_mut(),
            ))
        };
        assert_eq!(note, None);
    }
}

#[test]
fn an_edit_after_a_lost_answer_goes_to_the_card_that_the_server_made() {
    for fault in FAULTS_AFTER_A_CREATE {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
        *fault(&mut fixture.refusal.0.lock().unwrap()) = true;
        fixture.upload_and_refresh();
        *fault(&mut fixture.refusal.0.lock().unwrap()) = false;

        let (uid, _) = fixture
            .backend
            .cached_contacts()
            .into_iter()
            .next()
            .expect("the cached contact");
        let vcard = fixture.cached(&uid).replace(BAD, "corrected");
        let extra = fixture.backend.cached_extra(&uid);
        fixture.save_offline(&vcard, extra.as_deref());
        fixture.upload_and_refresh();

        assert!(fixture.only_dora().contains("corrected"));
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
        assert_eq!(fixture.backend.cached_contacts().len(), 1);
    }
}

/// An import of a contact that the server already has with other details.
#[test]
fn a_second_try_does_not_change_an_older_card_with_the_same_uid() {
    let fixture = Fixture::start();
    let older = ContactCard::simple(fixture.book_id.clone(), "Dora Older", "old@example.com")
        .with_uid(LOCAL_UIDS[1]);
    fixture
        .client
        .contact_create(&fixture.server.account_id(), &older)
        .expect("the server made the card");
    fixture.create_offline_as(LOCAL_UIDS[1]);
    fixture.refusal.refuse("forbidden", "");
    fixture.upload_and_refresh();
    fixture.refusal.0.lock().unwrap().error = None;

    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Dora Older", "old@example.com"]));
    fixture.only_dora();
}

/// Another client deleted the card before the client learned about it.
#[test]
fn an_offline_contact_is_made_again_when_its_card_is_gone() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline();
    fixture.refusal.0.lock().unwrap().lose_create_answers = true;
    fixture.upload_and_refresh();
    fixture.refusal.0.lock().unwrap().lose_create_answers = false;
    let card: Value = serde_json::from_str(&fixture.only_dora()).unwrap();
    fixture
        .client
        .contact_destroy(
            &fixture.server.account_id(),
            &Id::new(card["id"].as_str().unwrap()),
        )
        .expect("the server deleted the card");

    fixture.upload_and_refresh();

    fixture.only_dora();
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
}

#[test]
fn the_first_create_of_an_offline_contact_does_not_look_for_a_card() {
    let fixture = Fixture::start();
    fixture.create_offline();

    fixture.upload_and_refresh();

    fixture.only_dora();
    assert_eq!(fixture.refusal.0.lock().unwrap().uid_queries, 0);
}

impl Fixture {
    /// Adds the contact of [`Fixture::create_offline_as`] with the `uid` that it brings
    /// from a file, and loses the answer to its upload.
    fn import_with_a_lost_answer(&self) -> &'static str {
        let dora = self.create_offline_as(LOCAL_UIDS[1]);
        self.refusal.lose_create_answers(true);
        self.upload_and_refresh();
        self.refusal.lose_create_answers(false);
        self.only_dora();
        assert_eq!(self.offline_state(dora), E_OFFLINE_STATE_LOCALLY_CREATED);
        dora
    }

    /// Changes the note of the offline contact `uid`.
    fn correct_offline(&self, uid: &str) {
        let extra = self.backend.cached_extra(uid);
        self.save_offline(
            &self.cached(uid).replace(BAD, "corrected"),
            extra.as_deref(),
        );
    }

    /// The server gets a card of a different client with the `uid` of the import.
    fn add_older(&self, name: &str) {
        let older = ContactCard::simple(self.book_id.clone(), name, "old@example.com")
            .with_uid(LOCAL_UIDS[1]);
        self.client
            .contact_create(&self.server.account_id(), &older)
            .expect("the server made the card");
    }
}

#[test]
fn an_edit_of_an_import_after_a_lost_answer_makes_no_second_card() {
    let fixture = Fixture::start();
    let dora = fixture.import_with_a_lost_answer();

    fixture.correct_offline(dora);
    fixture.upload_and_refresh();

    assert!(fixture.only_dora().contains("corrected"));
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
    // SAFETY: a live cache and a NUL-terminated string.
    let sent = unsafe {
        let key = CString::new(format!("jmap-create-sent:{dora}")).unwrap();
        take_string(e_cache_dup_key(
            fixture.backend.cache.cast(),
            key.as_ptr(),
            ptr::null_mut(),
        ))
    };
    assert_eq!(sent, None);
}

/// The server drops the vendor property with the address, so its list is not what the client sent.
#[test]
fn an_edit_of_an_imported_list_finds_it_on_a_server_without_vendor_properties() {
    let fixture = Fixture::start();
    fixture.refusal.0.lock().unwrap().no_vendor_properties = true;
    let list = list_vcard(LOCAL_UIDS[1], &[("gone", "eve@example.com")]);
    fixture.save_offline(&list, None);
    fixture.refusal.lose_create_answers(true);
    fixture.upload_and_refresh();
    fixture.refusal.lose_create_answers(false);
    assert_eq!(fixture.cards_on_the_server().len(), 1);

    fixture.save_offline(&list.replace("Friends", "Colleagues"), None);
    fixture.upload_and_refresh();

    let cards = fixture.cards_on_the_server();
    assert_eq!(cards.len(), 1, "{cards:#?}");
    assert!(cards[0].contains("Colleagues"));
}

/// The second upload does not reach the server, so the card has the first text.
#[test]
fn an_import_that_changes_between_three_uploads_gets_one_card() {
    let fixture = Fixture::start();
    let dora = fixture.import_with_a_lost_answer();
    fixture.correct_offline(dora);
    fixture.refusal.be_down(true);
    fixture.upload_and_refresh();
    fixture.refusal.be_down(false);
    let again = fixture.cached(dora).replace("corrected", "final");
    fixture.save_offline(&again, None);

    fixture.upload_and_refresh();

    assert!(fixture.only_dora().contains("final"));
}

#[test]
fn an_edit_of_an_import_keeps_an_older_card_and_finds_its_own() {
    let fixture = Fixture::start();
    fixture.add_older("Someone Older");
    let dora = fixture.import_with_a_lost_answer();

    fixture.correct_offline(dora);
    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Someone Older", "old@example.com"]));
    assert!(fixture.only_dora().contains("corrected"));
    assert_eq!(fixture.cards_on_the_server().len(), 2);
}

/// The user copies a contact and changes the copy. No upload reached the server before.
#[test]
fn an_edited_copy_does_not_change_the_contact_that_the_user_copied() {
    let fixture = Fixture::start();
    let original = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{}\r\nFN:Dora Dean\r\nN:Dean;Dora;;;\r\nNOTE:{BAD}\r\nEND:VCARD\r\n",
        LOCAL_UIDS[1]
    );
    fixture.backend.create_contact(&original).unwrap();
    fixture.upload_and_refresh();
    let copy = fixture.create_offline_as(LOCAL_UIDS[1]);
    fixture.refusal.be_unavailable();
    fixture.upload_and_refresh();
    *fixture.refusal.0.lock().unwrap() = Refused::default();

    fixture.correct_offline(copy);
    fixture.upload_and_refresh();

    let cards = fixture.cards_on_the_server();
    assert_eq!(cards.len(), 2, "{cards:#?}");
    assert!(cards.iter().any(|card| card.contains(BAD)), "{cards:#?}");
}

/// The user sees the same contact two times and deletes the original.
#[test]
fn a_copy_stays_when_the_user_deletes_the_original_before_the_next_upload() {
    for (uid, edited) in LOCAL_UIDS
        .into_iter()
        .flat_map(|uid| [(uid, false), (uid, true)])
    {
        let fixture = Fixture::start();
        fixture.create_offline_as(uid);
        fixture.upload_and_refresh();
        let id_of = |card: String| serde_json::from_str::<Value>(&card).unwrap()["id"].clone();
        let original = id_of(fixture.only_dora());
        fixture.create_offline_as(uid);
        fixture.refusal.be_unavailable();
        fixture.upload_and_refresh();
        *fixture.refusal.0.lock().unwrap() = Refused::default();

        if edited {
            fixture.correct_offline(uid);
        }
        fixture.delete_offline(&Id::new(original.as_str().unwrap()));
        fixture.upload_and_refresh();
        fixture.upload_and_refresh();

        let dora = fixture.only_dora();
        assert_eq!(dora.contains("corrected"), edited, "{uid}: {dora}");
        assert_ne!(id_of(dora), original, "{uid}");
        assert_eq!(fixture.backend.cached_contacts().len(), 1, "{uid}");
    }
}

/// The upload of a new list first creates its member, which is the copy.
#[test]
fn a_copy_in_a_new_list_stays_when_the_user_deletes_the_original() {
    let fixture = Fixture::start();
    let copy = fixture.create_offline_as(LOCAL_UIDS[1]);
    fixture.upload_and_refresh();
    let id_of = |card: &Value| Id::new(card["id"].as_str().unwrap());
    let original = id_of(&fixture.card_with("Dora Dean"));
    fixture.create_offline_as(copy);
    fixture.refusal.be_unavailable();
    fixture.upload_and_refresh();
    *fixture.refusal.0.lock().unwrap() = Refused::default();

    // EDS uploads the rows in no useful order, so the list can come before its member.
    fixture.save_offline(&list_vcard("0-list", &[(copy, "")]), None);
    fixture.delete_offline(&original);
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_ne!(id_of(&fixture.card_with(BAD)), original);
    assert_eq!(fixture.cards_on_the_server().len(), 2);
}

/// A list with `members`: the uid of each contact in the cache, and its address.
fn list_vcard(uid: &str, members: &[(&str, &str)]) -> String {
    let members: String = members
        .iter()
        .map(|(uid, email)| {
            format!(
                "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={uid};X-EVOLUTION-DEST-EMAIL={email}:{email}\r\n"
            )
        })
        .collect();
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Friends\r\nX-EVOLUTION-LIST:TRUE\r\n\
         {members}END:VCARD\r\n"
    )
}

/// EDS uploads the offline changes in the order of their uids, from the last to the first.
const LIST_FIRST_OR_LAST: [&str; 2] = [
    "ffffffffffffffffffffffffffffffffffffffff",
    "0000000000000000000000000000000000000000",
];

impl Fixture {
    /// The one card on the server with `text`.
    fn card_with(&self, text: &str) -> Value {
        let mut cards = self.cards_on_the_server();
        cards.retain(|card| card.contains(text));
        assert_eq!(cards.len(), 1, "{cards:#?}");
        serde_json::from_str(&cards[0]).unwrap()
    }

    /// Checks that Dora is a member of the one list, on the server and in the cache.
    fn assert_dora_is_in_the_list(&self, case: &str) {
        let dora = self.card_with(r#""full":"Dora Dean""#);
        let list = self.card_with("Friends");
        let dora_uid = dora["uid"].as_str().unwrap();
        assert_eq!(list["members"][dora_uid], true, "{case}: {list:#}");
        let shown = self.cached(list["id"].as_str().unwrap());
        let shown = shown.replace("\r\n ", "");
        let id = dora["id"].as_str().unwrap();
        assert!(
            shown.contains(&format!("X-EVOLUTION-DEST-CONTACT-UID={id}")),
            "{case}: {shown}"
        );
    }
}

#[test]
fn a_new_list_keeps_a_contact_of_the_same_offline_time() {
    let orders = LIST_FIRST_OR_LAST.map(|list| LOCAL_UIDS.map(|dora| (list, dora)));
    for (list, dora) in orders.into_iter().flatten() {
        let fixture = Fixture::start();
        fixture.create_offline_as(dora);
        fixture.save_offline(&list_vcard(list, &[(dora, "dora@example.com")]), None);

        fixture.upload_and_refresh();

        fixture.assert_dora_is_in_the_list(list);
        for uid in [dora, list] {
            assert_eq!(fixture.offline_state(uid), E_OFFLINE_STATE_UNKNOWN);
        }
        assert_eq!(fixture.backend.cached_contacts().len(), 2);
    }
}

#[test]
fn an_offline_edit_of_a_list_keeps_a_contact_of_the_same_offline_time() {
    for dora in ["ffffffffffffffffffffffffffffffffffffffff", LOCAL_UIDS[0]] {
        let fixture = Fixture::start();
        let alice = fixture.add_contact("Alice Adams");
        let member = (alice.as_str(), "a@example.com");
        let (list, _) = fixture
            .backend
            .create_contact(&list_vcard("new", &[member]))
            .expect("the server made the list");
        fixture.create_offline_as(dora);
        let edited = list_vcard(&list, &[member, (dora, "dora@example.com")]);
        fixture.save_offline(&edited, fixture.backend.cached_extra(&list).as_deref());

        fixture.upload_and_refresh();

        fixture.assert_dora_is_in_the_list(dora);
        let members = &fixture.card_with("Friends")["members"];
        assert_eq!(members.as_object().unwrap().len(), 2, "{members}");
    }
}

/// Another client adds Cid to the list before the upload.
#[test]
fn an_offline_edit_of_a_list_keeps_a_member_that_another_client_added() {
    for names in [&["Ann"][..], &["Ann", "Ben", "Dan"]] {
        let fixture = Fixture::start();
        let people = ["Ann", "Ben", "Cid", "Dan"].map(|name| (name, fixture.add_contact(name)));
        let uid_of = |name: &str| {
            let card = fixture.card_with(&format!(r#""full":"{name}""#));
            card["uid"].as_str().unwrap().to_owned()
        };
        let vcard = |uid: &str, names: &[&str]| {
            let people = people.iter().filter(|(name, _)| names.contains(name));
            let members: Vec<_> = people
                .map(|(_, id)| (id.as_str(), "a@example.com"))
                .collect();
            list_vcard(uid, &members)
        };
        let created = fixture
            .backend
            .create_contact(&vcard("new", &["Ann", "Ben"]));
        let (list, _) = created.expect("the server made the list");
        fixture.upload_and_refresh();
        let base = fixture.backend.cached_extra(&list);
        fixture.save_offline(&vcard(&list, names), base.as_deref());
        let patch = json!({format!("members/{}", uid_of("Cid")): true});
        let account = fixture.server.account_id();
        let id = Id::from(list.as_str());
        let updated = fixture.client.contact_update(&account, &id, patch);
        updated.expect("the server takes the change");

        fixture.upload_and_refresh();

        let card = fixture.card_with("Friends");
        let members = card["members"].as_object().unwrap();
        let expected = names
            .iter()
            .chain(&["Cid"])
            .map(|name| (uid_of(name), json!(true)));
        assert_eq!(*members, expected.collect(), "{names:?}");
        assert_eq!(fixture.notices(), [""; 0]);
    }
}

/// The user imports a contact, deletes it, and imports it again with a list, all offline
/// but the first import.
#[test]
fn a_list_names_the_second_import_of_a_contact() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[1]);
    fixture.upload_and_refresh();
    let first = fixture.card_with("Dora Dean")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fixture.delete_offline(&Id::from(first.as_str()));
    fixture.upload_and_refresh();
    assert_eq!(fixture.cards_on_the_server(), [""; 0]);

    fixture.create_offline_as(dora);
    let list = LIST_FIRST_OR_LAST[0];
    fixture.save_offline(&list_vcard(list, &[(dora, "dora@example.com")]), None);
    fixture.upload_and_refresh();

    fixture.assert_dora_is_in_the_list("second import");
}

/// A list that is saved with a connection creates the contact, which still waits here.
#[test]
fn an_edit_after_a_list_created_the_contact_goes_to_the_same_card() {
    for uid in LOCAL_UIDS {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(uid);
        fixture
            .backend
            .create_contact(&list_vcard("new", &[(dora, "dora@example.com")]))
            .expect("the server made the list");
        let card = fixture.card_with("Dora Dean");
        change_on_the_server(&fixture, &Id::from(card["id"].as_str().unwrap()));
        let edited = fixture.with_line(dora, "NICKNAME:Dee");
        fixture.save_offline(&edited, fixture.backend.cached_extra(dora).as_deref());

        fixture.upload_and_refresh();

        let card = fixture.only_dora();
        assert!(card.contains("Dee"), "{uid}: {card}");
        assert!(card.contains("new@example.com"), "{uid}: {card}");
        fixture.assert_dora_is_in_the_list(uid);
        assert_eq!(fixture.backend.cached_contacts().len(), 2);
    }
}

/// The user imports a file with a contact and with a list that names it, with a connection.
#[test]
fn a_list_that_is_imported_with_its_contact_keeps_the_contact() {
    let fixture = Fixture::start();
    let dora = LOCAL_UIDS[1];
    fixture
        .backend
        .create_contact(&format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{dora}\r\nFN:Dora Dean\r\nEND:VCARD\r\n"
        ))
        .expect("the server made the contact");

    fixture
        .backend
        .create_contact(&list_vcard("list-1", &[(dora, "dora@example.com")]))
        .expect("the server made the list");

    fixture.assert_dora_is_in_the_list("import");
}

/// The `UID` of a contact in a file from a different account of Evolution, or from another program.
const IMPORTED_UIDS: [&str; 3] = [
    "pas-id-6A51C3D200000001",
    "0123456789abcdef0123456789abcdef01234567",
    "imported-1",
];

fn dora_vcard(uid: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Dora Dean\r\nEND:VCARD\r\n")
}

/// Evolution imports the entries in the order of the file.
#[test]
fn an_imported_list_keeps_its_contact_in_each_order_of_the_file() {
    for uid in IMPORTED_UIDS {
        for list_first in [false, true] {
            let fixture = Fixture::start();
            let list = list_vcard("list-1", &[(uid, "dora@example.com")]);
            let mut file = [dora_vcard(uid), list];
            if list_first {
                file.reverse();
            }
            for entry in file {
                fixture
                    .backend
                    .create_contact(&entry)
                    .expect("the server made the card");
            }
            fixture.upload_and_refresh();

            fixture.assert_dora_is_in_the_list(&format!("{uid}, list first: {list_first}"));
        }
    }
}

/// Evolution writes the address of a member in the value only, for example in an export.
#[test]
fn an_imported_list_of_evolution_keeps_its_contact_in_each_order_of_the_file() {
    for no_vendor_properties in [false, true] {
        for list_first in [false, true] {
            let fixture = Fixture::start();
            fixture.refusal.0.lock().unwrap().no_vendor_properties = no_vendor_properties;
            let uid = IMPORTED_UIDS[0];
            let list = format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:list-1\r\nFN:Friends\r\n\
                 X-EVOLUTION-LIST:TRUE\r\nEMAIL;X-EVOLUTION-DEST-CONTACT-UID={uid};\
                 X-EVOLUTION-DEST-EMAIL-NUM=0;X-EVOLUTION-DEST-HTML-MAIL=FALSE;\
                 X-EVOLUTION-PARENT-CL=0:Dora Dean <old@example.com>\r\nEND:VCARD\r\n"
            );
            let contact = dora_vcard(uid).replace("FN:", "EMAIL:dora@example.com\r\nFN:");
            let mut file = [contact, list];
            if list_first {
                file.reverse();
            }
            for entry in file {
                fixture
                    .backend
                    .create_contact(&entry)
                    .expect("the server made the card");
            }
            fixture.upload_and_refresh();

            fixture.assert_dora_is_in_the_list(&format!(
                "no vendor properties: {no_vendor_properties}, list first: {list_first}"
            ));
        }
    }
}

/// An export of another account names each contact by its id there. Eve has that id here.
#[test]
fn a_list_from_another_account_names_no_different_person() {
    for offline in [false, true] {
        for no_vendor_properties in [false, true] {
            let fixture = Fixture::start();
            fixture.refusal.0.lock().unwrap().no_vendor_properties = no_vendor_properties;
            let eve = fixture.add_contact("Eve Evans");
            fixture.upload_and_refresh();
            let list = list_vcard("list-1", &[(eve.as_str(), "dora@example.com")]);
            if offline {
                fixture.save_offline(&list, None);
            } else {
                fixture
                    .backend
                    .create_contact(&list)
                    .expect("the server made the list");
            }

            fixture.upload_and_refresh();

            let addresses = usize::from(!no_vendor_properties);
            assert_eq!(fixture.list_sizes(), (0, addresses), "offline: {offline}");
        }
    }
}

/// A file names Vera by `C5`. Here she got an id that another contact has in the file.
#[test]
fn an_imported_list_names_no_contact_that_waits_for_its_deletion() {
    for list in LIST_FIRST_OR_LAST {
        let fixture = Fixture::start();
        let vera = exported("C5", "Vera Newman", "vera@example.com");
        let (id, _) = fixture.backend.create_contact(&vera).unwrap();
        fixture.upload_and_refresh();
        fixture.set_online(false);
        fixture.delete(&[&id]).unwrap();
        let members = [("C5", "vera@example.com"), (&*id, "dora@example.com")];
        fixture.save_offline(&list_vcard(list, &members), None);

        fixture.set_online(true);
        fixture.upload_and_refresh();

        assert_eq!(fixture.list_sizes(), (0, 2), "{list}");
    }
}

/// The user adds a contact and a list, and then gives the contact a new name and address.
#[test]
fn a_new_list_keeps_an_offline_contact_that_changed_after_it() {
    for list in LIST_FIRST_OR_LAST {
        for vera in LOCAL_UIDS {
            let fixture = Fixture::start();
            fixture.save_offline(&exported(vera, "Vera Newman", "new@example.com"), None);
            let member = "X-EVOLUTION-DEST-NAME=Vera Oldenburg:Vera Oldenburg <old@example.com>";
            let list = list_vcard(list, &[(vera, "old@example.com")])
                .replace(":old@example.com", &format!(";{member}"));
            fixture.save_offline(&list, None);

            fixture.upload_and_refresh();

            assert_eq!(fixture.list_sizes(), (1, 0), "{list}");
        }
    }
}

/// The user changes the imported contact before the import of its list ends.
#[test]
fn an_imported_list_keeps_a_contact_that_changed_after_its_import() {
    for list_first in [false, true] {
        let fixture = Fixture::start();
        let uid = IMPORTED_UIDS[0];
        let list = list_vcard("list-1", &[(uid, "old@example.com")]);
        if list_first {
            fixture.backend.create_contact(&list).unwrap();
        }
        let vera = exported(uid, "Vera Newman", "new@example.com");
        fixture.backend.create_contact(&vera).unwrap();
        if !list_first {
            fixture.backend.create_contact(&list).unwrap();
        }

        fixture.upload_and_refresh();

        assert_eq!(fixture.list_sizes(), (1, 0), "list first: {list_first}");
    }
}

/// Two files of different accounts can use one short id for different persons.
#[test]
fn an_imported_list_does_not_name_a_person_of_another_file() {
    for offline in [false, true] {
        for list_first in [false, true] {
            let fixture = Fixture::start();
            if offline {
                fixture.set_online(false);
            }
            let mut files = [
                exported("C7", "Eve Evans", "eve@example.com"),
                list_vcard("list-1", &[("C7", "dora@example.com")]),
            ];
            if list_first {
                files.reverse();
            }
            for entry in &files {
                fixture.backend.create_contact(entry).unwrap();
            }
            if offline {
                fixture.set_online(true);
            }

            fixture.upload_and_refresh();

            let case = format!("offline: {offline}, list first: {list_first}");
            assert_eq!(fixture.list_sizes(), (0, 1), "{case}");
        }
    }
}

/// A contact of an export of another account, where `uid` is its id.
/// Offline, the user copies a contact here from another address book, and then makes a
/// list with the copy. The upload of the list can create the copy first.
#[test]
fn a_copy_from_another_address_book_shows_one_time_beside_its_new_list() {
    let cases = LIST_FIRST_OR_LAST.map(|list| [(list, false), (list, true)]);
    for (long_id, (list, edited)) in [false, true]
        .into_iter()
        .flat_map(|long_id| cases.into_iter().flatten().map(move |case| (long_id, case)))
    {
        let other = Fixture::start();
        let dora = exported("other", "Dora Dean", "dora@example.com");
        let (id, _) = other.backend.create_contact(&dora).unwrap();
        let mut copied = other.backend.cached_contact_vcard(&id);
        if long_id {
            // Some servers have ids that no local uid can be confused with.
            let id = format!("UID:{id}\r");
            copied = copied.replace(&id, "UID:4c1d6b7e-long-id-of-a-server\r");
        }
        let fixture = Fixture::start();
        fixture.set_online(false);

        let (copy, _) = fixture.backend.create_contact(&copied).unwrap();
        fixture.save_offline(&list_vcard(list, &[(&copy, "dora@example.com")]), None);
        if edited {
            fixture.save_offline(&fixture.with_line(&copy, "NOTE:corrected"), None);
        }
        fixture.set_online(true);
        fixture.upload_and_refresh();
        fixture.upload_and_refresh();

        assert_eq!(fixture.notices(), [""; 0], "{list} {edited}");
        assert_eq!(fixture.backend.cached_contacts().len(), 2, "{list}");
        assert_eq!(fixture.cards_on_the_server().len(), 2, "{list}");
        assert_eq!(fixture.only_dora().contains("corrected"), edited, "{list}");
        fixture.assert_dora_is_in_the_list(list);
    }
}

/// The user sees a contact and adds a copy of it, both offline. The answer to the create
/// of the copy gets lost. The next try must not take the original for that copy.
#[test]
fn a_copy_with_a_lost_answer_does_not_undo_an_offline_edit_of_the_original() {
    for (edited, is_refused) in [(false, false), (true, false), (true, true)] {
        let fixture = Fixture::start();
        let dora = exported("other", "Dora Dean", "dora@example.com");
        let (original, _) = fixture.backend.create_contact(&dora).unwrap();
        fixture.upload_and_refresh();
        let copy = fixture.backend.cached_contact_vcard(&original);
        let copy = copy.replace(&format!("UID:{original}\r"), "UID:waiting-copy-of-dora\r");
        fixture.set_online(false);
        if edited {
            let note = if is_refused { BAD } else { "corrected" };
            fixture.edit_offline(&Id::from(original.as_str()), &format!("NOTE:{note}"));
        }
        if is_refused {
            fixture
                .refusal
                .refuse("forbidden", "the word is not permitted");
            fixture.set_online(true);
            fixture.upload_and_refresh();
            fixture.set_online(false);
        }
        fixture.backend.create_contact(&copy).unwrap();

        fixture.refusal.lose_create_answers(true);
        fixture.set_online(true);
        fixture.upload_and_refresh();
        fixture.refusal.lose_create_answers(false);
        fixture.upload_and_refresh();
        fixture.upload_and_refresh();

        let cards = fixture.cards_on_the_server();
        let corrected = cards.iter().filter(|card| card.contains("corrected"));
        let is_saved = edited && !is_refused;
        assert_eq!(corrected.count(), usize::from(is_saved), "{cards:#?}");
        let shown = fixture.cached(&original);
        assert_eq!(shown.contains(BAD), is_refused, "{shown}");
        assert_eq!(cards.len(), 2, "edited: {edited}: {cards:#?}");
        assert_eq!(fixture.backend.cached_contacts().len(), 2);
    }
}

/// As above, with a connection. The server refused the edit of the original, so it waits.
#[test]
fn a_second_try_to_add_a_copy_does_not_undo_a_refused_edit_of_the_original() {
    let fixture = Fixture::start();
    let dora = exported("other", "Dora Dean", "dora@example.com");
    let (original, _) = fixture.backend.create_contact(&dora).unwrap();
    fixture.upload_and_refresh();
    let copy = fixture.backend.cached_contact_vcard(&original);
    let copy = copy.replace(&format!("UID:{original}\r"), "UID:copy-of-dora\r");
    fixture.edit_offline(&Id::from(original.as_str()), &format!("NOTE:{BAD}"));
    fixture
        .refusal
        .refuse("forbidden", "the word is not permitted");
    fixture.upload_and_refresh();

    fixture.refusal.lose_create_answers(true);
    fixture.backend.create_contact(&copy).unwrap_err();
    fixture.refusal.lose_create_answers(false);
    let (added, _) = fixture.backend.create_contact(&copy).unwrap();

    assert_ne!(added, original);
    let shown = fixture.cached(&original);
    assert!(shown.contains(BAD), "{shown}");
}

/// The user sees a contact, adds a copy of it offline, and deletes the copy again after the
/// answer to its create got lost.
#[test]
fn a_deleted_copy_with_a_lost_answer_does_not_come_back_beside_the_original() {
    let fixture = Fixture::start();
    let dora = exported("other", "Dora Dean", "dora@example.com");
    let (original, _) = fixture.backend.create_contact(&dora).unwrap();
    fixture.upload_and_refresh();
    let copy = fixture.backend.cached_contact_vcard(&original);
    let copy = copy.replace(&format!("UID:{original}\r"), "UID:waiting-copy-of-dora\r");
    fixture.set_online(false);
    let (copy, _) = fixture.backend.create_contact(&copy).unwrap();
    fixture.refusal.lose_create_answers(true);
    fixture.set_online(true);
    fixture.upload_and_refresh();
    fixture.set_online(false);
    fixture.refusal.lose_create_answers(false);
    assert_eq!(fixture.cards_on_the_server().len(), 2);

    fixture.delete(&[&copy]).unwrap();
    fixture.set_online(true);
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    fixture.only_dora();
    let rows = fixture.backend.cached_contacts();
    assert_eq!(rows.keys().collect::<Vec<_>>(), [&original]);
}

fn exported(uid: &str, name: &str, address: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{address}\r\nEND:VCARD\r\n"
    )
}

impl Fixture {
    /// Goes online or offline, and waits until the backend knows it.
    fn set_online(&self, online: bool) {
        // EDS goes online again at once if it can reach the port of the server.
        let address = self.server.origin();
        let port = address.rsplit(':').next().unwrap().trim_end_matches('/');
        let port = if online { port.parse().unwrap() } else { 1 };
        // SAFETY: a live backend, which owns its source.
        unsafe {
            let source = e_backend_get_source(self.backend.raw.cast());
            let name = E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr();
            e_source_authentication_set_port(e_source_get_extension(source, name).cast(), port);
            e_backend_set_online(self.backend.raw.cast(), online.into());
        }
        self.run_queued_refreshes();
        if online {
            self.connect();
        }
    }
}

/// The ids of the other account name different persons here, before or during the import.
#[test]
fn an_import_from_another_account_loses_no_contact_and_no_list_member() {
    // Alice is `C1`. The next ids are `C2`, `C3` and `C4`.
    // Stalwart is such a server with no vendor properties.
    for ([dora, eve, friends], no_vendor_properties) in
        [(["C1", "C2", "C3"], false), (["C3", "C2", "C4"], true)]
    {
        let file = [
            exported(dora, "Dora Dean", "dora@example.com"),
            exported(eve, "Eve Evans", "eve@example.com"),
            list_vcard(
                friends,
                &[(dora, "dora@example.com"), (eve, "eve@example.com")],
            ),
        ];
        for offline in [false, true] {
            for list_first in [false, true] {
                let file = file.clone();
                import_from_another_account(file, offline, no_vendor_properties, list_first);
            }
        }
    }
}

fn import_from_another_account(
    mut file: [String; 3],
    offline: bool,
    no_vendor_properties: bool,
    list_first: bool,
) {
    let case = format!(
        "offline: {offline}, no vendor properties: {no_vendor_properties}, \
         list first: {list_first}, {file:?}"
    );
    let fixture = Fixture::start();
    fixture.refusal.0.lock().unwrap().no_vendor_properties = no_vendor_properties;
    assert_eq!(fixture.add_contact("Alice Adams").as_str(), "C1");
    fixture.upload_and_refresh();
    if list_first {
        file.rotate_right(1);
    }
    if offline {
        fixture.set_online(false);
    }

    let uids: Vec<String> = file
        .iter()
        .map(|entry| fixture.backend.create_contact(entry))
        .map(|imported| imported.unwrap_or_else(|error| panic!("{case}: {error}")).0)
        .collect();
    if offline {
        assert_eq!(fixture.cards_on_the_server().len(), 1, "{case}");
        // The row then keeps its contacts also after a restart.
        let list = fixture.cached(&uids[2]);
        assert!(list_first || uids[..2].iter().all(|uid| list.contains(uid)));
        fixture.set_online(true);
    }
    if offline {
        fixture.upload_and_refresh();
        fixture.upload_and_refresh();
    } else {
        // The import itself queues the refresh that completes the list.
        fixture.run_queued_refreshes();
    }

    assert_eq!(fixture.cards_on_the_server().len(), 4, "{case}");
    assert_eq!(fixture.list_sizes(), (2, 0), "{case}");
    let list = fixture.card_with("Friends");
    for name in ["Dora Dean", "Eve Evans"] {
        let person = fixture.card_with(&format!(r#""full":"{name}""#));
        let uid = person["uid"].as_str().unwrap();
        assert_eq!(list["members"][uid], true, "{case}, {name}: {list:#}");
    }
}

/// Alice and Bob have one address, and the same id in their accounts.
#[test]
fn an_import_from_another_account_keeps_a_person_with_the_address_of_another_one() {
    let fixture = Fixture::start();
    let alice = fixture.add_contact("Alice Adams");
    fixture.upload_and_refresh();
    let bob = exported(alice.as_str(), "Bob Adams", "a@example.com");
    let bob = bob.replace("FN:", "X-JMAP-UID:urn:uuid:bob\r\nFN:");

    fixture.backend.create_contact(&bob).expect("a new contact");

    assert_eq!(fixture.cards_on_the_server().len(), 2);
}

impl Fixture {
    /// The export of an account with a contact list that a different client made.
    ///
    /// Such a list has no name and no address of its members.
    fn export_of_another_client() -> [String; 3] {
        let fixture = Self::start();
        let account_id = fixture.server.account_id();
        let uid_of = |name: &str| format!("urn:uuid:{name}");
        let [dora, eve] = ["Dora Dean", "Eve Evans"].map(|name| {
            let mut card = ContactCard::simple(fixture.book_id.clone(), name, "a@example.com");
            card.uid = Some(uid_of(&name[..3]));
            fixture
                .client
                .contact_create(&account_id, &card)
                .unwrap()
                .id
                .unwrap()
        });
        let mut list = ContactCard::simple(fixture.book_id.clone(), "Friends", "x@example.com");
        list.emails = None;
        list.uid = Some(uid_of("Friends"));
        list.kind = Some("group".to_owned());
        list.members = Some(["Dor", "Eve"].map(|name| (uid_of(name), true)).into());
        let list = fixture.client.contact_create(&account_id, &list).unwrap();
        fixture.upload_and_refresh();
        [dora, eve, list.id.unwrap()].map(|id| fixture.cached(id.as_str()))
    }

    fn assert_dora_and_eve_are_in_the_list(&self, case: &str) {
        let list = self.card_with("Friends");
        let shown = self.cached(list["id"].as_str().unwrap());
        let shown = shown.replace("\r\n ", "");
        assert_eq!(self.list_sizes(), (2, 0), "{case}: {list:#}");
        assert!(
            list.get("muelli.github.io:memberDetails").is_none(),
            "{case}: {list:#}"
        );
        for name in ["Dora Dean", "Eve Evans"] {
            let person = self.card_with(&format!(r#""full":"{name}""#));
            assert_eq!(
                list["members"][person["uid"].as_str().unwrap()],
                true,
                "{case}, {name}"
            );
            let id = person["id"].as_str().unwrap();
            // EDS writes the parameters in no fixed order.
            let named = [':', ';'].map(|end| format!("DEST-CONTACT-UID={id}{end}"));
            assert!(
                named.iter().any(|line| shown.contains(line)),
                "{case}, {name}: {shown}"
            );
        }
    }
}

/// The ids of the members name different persons here, or nobody.
#[test]
fn an_imported_list_with_no_addresses_names_the_contacts_of_its_file() {
    let file = Fixture::export_of_another_client();
    for others in [0, 1, 2, 3] {
        for offline in [false, true] {
            for order in [[0, 1, 2], [2, 0, 1], [0, 2, 1]] {
                let case = format!("others: {others}, offline: {offline}, order: {order:?}");
                let fixture = Fixture::start();
                for name in ["Alice Adams", "Bob Baker", "Carol Clark"]
                    .iter()
                    .take(others)
                {
                    fixture.add_contact(name);
                }
                fixture.upload_and_refresh();
                if offline {
                    fixture.set_online(false);
                }

                for index in order {
                    let imported = fixture.backend.create_contact(&file[index]);
                    imported.unwrap_or_else(|error| panic!("{case}, {index}: {error}"));
                }
                if offline {
                    fixture.set_online(true);
                    fixture.upload_and_refresh();
                    fixture.upload_and_refresh();
                } else {
                    // The import itself queues the refresh that shows the members.
                    fixture.run_queued_refreshes();
                }

                assert_eq!(fixture.cards_on_the_server().len(), others + 3, "{case}");
                fixture.assert_dora_and_eve_are_in_the_list(&case);
            }
        }
    }
}

/// The new id of the one member is the old id of the other one.
#[test]
fn members_that_swap_their_ids_stay_two_contacts() {
    let line = |id: &str| format!("EMAIL;X-EVOLUTION-DEST-CONTACT-UID={id}:{id}\r\n");
    let list = list_vcard("list-1", &[("C3", "dora@example.com")]).replace(
        "END:VCARD",
        &format!("{}{}END:VCARD", line("C1"), line("C2")),
    );
    let new_uids = [("C1", "C2"), ("C2", "C1"), ("C3", "C4")];
    let new_uids = new_uids.map(|(old, new)| (old.to_owned(), new.to_owned()));
    // SAFETY: this test owns the contact.
    let replaced = unsafe {
        let list = marshal::contact_from_vcard(&list);
        marshal::replace_member_uids(list, &new_uids.into());
        let text = marshal::vcard_from_contact(list).unwrap();
        gobject_sys::g_object_unref(list.cast());
        text.replace("\r\n ", "")
    };

    let members = jmap_book_sync::named_members(&replaced);
    assert_eq!(members.len(), 1, "{replaced}");
    assert_eq!(members[0].uid, "C4");
    assert_eq!(members[0].address, "dora@example.com");
    let (first, second) = (line("C2"), line("C1"));
    assert!(replaced.find(&first) < replaced.find(&second), "{replaced}");
    assert!(replaced.contains(&first), "{replaced}");
}

/// The server gives Dora the id that Eve had in the account of the file.
#[test]
fn an_imported_list_keeps_a_member_whose_old_id_is_the_new_id_of_another_one() {
    let people = [("D9", "Dora Dean", "dora"), ("C1", "Eve Evans", "eve")];
    let [dora, list, eve] = [0, 1, 2];
    // A file with the uid of each card and with the addresses, or with only one of them.
    for (has_uids, has_addresses) in [(true, true), (true, false), (false, true)] {
        // The number of entries that come offline.
        for (offline, order) in [
            (0, [dora, list, eve]),
            (0, [dora, eve, list]),
            // The upload of the list can create Dora.
            (2, [dora, list, eve]),
            (3, [list, eve, dora]),
        ] {
            let case = format!("{has_uids}, {has_addresses}, offline: {offline}, {order:?}");
            let fixture = Fixture::start();
            fixture.upload_and_refresh();
            if offline > 0 {
                fixture.set_online(false);
            }
            let mut lines = String::new();
            let [dora, eve] = people.map(|(id, name, key)| {
                let address = format!("{key}@example.com");
                let mut person = exported(id, name, &address);
                let mut params = format!("X-EVOLUTION-DEST-CONTACT-UID={id}");
                if has_uids {
                    person = person.replace("FN:", &format!("X-JMAP-UID:urn:uuid:{key}\r\nFN:"));
                    params += &format!(";X-JMAP-UID=\"urn:uuid:{key}\"");
                }
                let mut value = id;
                if has_addresses {
                    params += &format!(";X-EVOLUTION-DEST-EMAIL={address}");
                    value = &address;
                }
                lines += &format!("EMAIL;{params}:{value}\r\n");
                person
            });
            let list = list_vcard(LIST_FIRST_OR_LAST[0], &[]);
            let list = list.replace("END:VCARD", &format!("{lines}END:VCARD"));
            let file = [dora, list, eve];

            for (count, index) in order.into_iter().enumerate() {
                if count > 0 && count == offline {
                    fixture.set_online(true);
                    fixture.upload_and_refresh();
                }
                fixture.backend.create_contact(&file[index]).unwrap();
            }
            if offline == order.len() {
                fixture.set_online(true);
                fixture.upload_and_refresh();
            }
            fixture.upload_and_refresh();

            let list = fixture.card_with("Friends");
            assert_eq!(fixture.list_sizes(), (2, 0), "{case}: {list:#}");
            for (_, name, key) in people {
                let person = fixture.card_with(&format!(r#""full":"{name}""#));
                let uid = person["uid"].as_str().unwrap();
                assert_eq!(list["members"][uid], true, "{case}, {name}: {list:#}");
                if has_addresses {
                    let detail = &list["muelli.github.io:memberDetails"][uid];
                    assert_eq!(detail["email"], format!("{key}@example.com"), "{case}");
                }
            }
            if offline < order.len() {
                assert_eq!(fixture.card_with("Dora Dean")["id"], "C1", "{case}");
            }
        }
    }
}

/// One line has the uid from the file, and the other one has the server id.
#[test]
fn a_new_list_that_names_one_person_two_times_has_one_member() {
    let fixture = Fixture::start();
    let dora = exported("pas-id-1", "Dora Dean", "dora@example.com");
    let (id, _) = fixture.backend.create_contact(&dora).unwrap();
    fixture.upload_and_refresh();

    let twice = [("pas-id-1", "dora@example.com"), (&*id, "dora@example.com")];
    let list = list_vcard("list-1", &twice);
    fixture.backend.create_contact(&list).unwrap();
    fixture.upload_and_refresh();

    assert_eq!(fixture.list_sizes(), (1, 0));
}

/// The list still has the old name and the old address of Dora.
#[test]
fn an_edit_that_names_a_changed_member_again_keeps_one_member() {
    let fixture = Fixture::start();
    let dora = exported("pas-id-1", "Dora Dean", "dora@example.com");
    let (dora, _) = fixture.backend.create_contact(&dora).unwrap();
    fixture.upload_and_refresh();
    let list = list_vcard("list-1", &[(&dora, "dora@example.com")]);
    let (list, _) = fixture.backend.create_contact(&list).unwrap();
    fixture.upload_and_refresh();
    let patch = json!({ "name": { "full": "Dora New" }, "emails": { "e0": { "address": "new@example.com" } } });
    let account_id = fixture.server.account_id();
    let id = Id::from(dora.as_str());
    fixture
        .client
        .contact_update(&account_id, &id, patch)
        .unwrap();
    fixture.upload_and_refresh();

    let members = [
        (&*dora, "dora@example.com"),
        ("pas-id-1", "new@example.com"),
    ];
    let edited = list_vcard(&list, &members);
    // The editor writes the name that the list shows.
    let named = "X-EVOLUTION-DEST-NAME=Dora Dean;X-EVOLUTION-DEST-EMAIL=dora";
    let edited = edited.replace("X-EVOLUTION-DEST-EMAIL=dora", named);
    fixture.backend.modify_contact(&edited).unwrap();

    assert_eq!(fixture.list_sizes(), (1, 0));
}

/// The first click made the list, but the answer of the server did not arrive.
#[test]
fn a_second_save_of_a_list_with_a_foreign_id_makes_no_second_list() {
    let fixture = Fixture::start();
    let dora = exported("D9", "Dora Dean", "dora@example.com");
    fixture.backend.create_contact(&dora).unwrap();
    fixture.upload_and_refresh();
    let members = [("D9", "dora@example.com"), ("C1", "eve@example.com")];
    let list = list_vcard("pas-id-2", &members);
    fixture.refusal.lose_create_answers(true);
    fixture.backend.create_contact(&list).unwrap_err();
    fixture.refusal.lose_create_answers(false);

    fixture.backend.create_contact(&list).unwrap();

    assert_eq!(fixture.cards_on_the_server().len(), 2);
    assert_eq!(fixture.list_sizes(), (1, 1));
}

/// Alice and Bob have one address, and the same id in their accounts.
#[test]
fn an_imported_list_names_the_person_with_the_address_of_another_one() {
    for list_first in [false, true] {
        let fixture = Fixture::start();
        let alice = fixture.add_contact("Alice Adams");
        fixture.upload_and_refresh();
        let id = alice.as_str();
        let bob = exported(id, "Bob Adams", "a@example.com");
        let bob = bob.replace("FN:", "X-JMAP-UID:urn:uuid:bob\r\nFN:");
        let list = list_vcard("list-1", &[(id, "a@example.com")]);
        let list = list.replace("EMAIL;", "EMAIL;X-JMAP-UID=\"urn:uuid:bob\";");
        let mut file = [bob, list];
        if list_first {
            file.reverse();
        }

        for entry in &file {
            fixture.backend.create_contact(entry).unwrap();
        }
        fixture.run_queued_refreshes();

        let list = fixture.card_with("Friends");
        assert_eq!(list["members"], json!({ "urn:uuid:bob": true }), "{list:#}");
        assert_eq!(fixture.list_sizes(), (1, 0), "{list:#}");
    }
}

/// A copy to a different address book of the same account keeps the ids.
#[test]
fn a_copied_list_with_no_addresses_keeps_its_contacts() {
    let fixture = Fixture::start();
    for contact in Fixture::export_of_another_client() {
        fixture.backend.create_contact(&contact).unwrap();
    }
    fixture.run_queued_refreshes();
    let id = fixture.card_with("Friends")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let copy = fixture.cached(&id).replace("Friends", "Colleagues");
    let copy = copy.replace(&format!("UID:{id}"), "UID:pas-id-1");

    let (copied, _) = fixture.backend.create_contact(&copy).unwrap();

    let members = |id: &str| {
        let cards = fixture.cards_on_the_server();
        let mut cards = cards
            .iter()
            .map(|card| serde_json::from_str::<Value>(card).unwrap());
        cards.find(|card| card["id"] == id).unwrap()["members"].clone()
    };
    assert_eq!(members(&copied), members(&id));
}

/// The export is older than the new name and the new address of the contact.
#[test]
fn an_old_export_of_a_contact_makes_no_second_card() {
    let fixture = Fixture::start();
    let alice = fixture.add_contact("Alice Adams");
    fixture.upload_and_refresh();
    let export = fixture.cached(alice.as_str());
    let renamed = export
        .replace("Alice Adams", "Alice Baker")
        .replace("Adams\\, Alice", "Baker\\, Alice")
        .replace("a@example.com", "b@example.com");
    fixture
        .backend
        .modify_contact(&renamed)
        .expect("the server took the edit");

    let again = fixture.backend.create_contact(&export);

    assert!(again.is_err(), "{again:?}");
    assert_eq!(fixture.cards_on_the_server().len(), 1);
}

/// Eve gets the id here that Dora has in the other account.
#[test]
fn an_imported_list_keeps_two_members_when_one_gets_the_id_of_the_other() {
    let eve = exported("C5", "Eve Evans", "eve@example.com");
    let dora = exported("C1", "Dora Dean", "dora@example.com");
    for offline in [false, true] {
        for eve_first in [false, true] {
            for dora_is_last in [false, true] {
                let mut members = [("C1", "dora@example.com"), ("C5", "eve@example.com")];
                if eve_first {
                    members.reverse();
                }
                let list = list_vcard("list-1", &members);
                let case = format!("{offline}, {eve_first}, {dora_is_last}");
                let fixture = Fixture::start();
                fixture.upload_and_refresh();
                if offline {
                    fixture.set_online(false);
                }
                let mut file = [&eve, &dora, &list];
                if dora_is_last {
                    file.swap(1, 2);
                }
                for entry in file {
                    fixture.backend.create_contact(entry).expect(&case);
                }
                if offline {
                    fixture.set_online(true);
                    fixture.upload_and_refresh();
                    fixture.upload_and_refresh();
                } else {
                    fixture.run_queued_refreshes();
                }

                assert_eq!(fixture.list_sizes(), (2, 0), "{case}");
                let list = fixture.card_with("Friends");
                let shown = fixture.cached(list["id"].as_str().unwrap());
                let shown = shown.replace("\r\n ", "");
                for name in ["Dora Dean", "Eve Evans"] {
                    let person = fixture.card_with(&format!(r#""full":"{name}""#));
                    let uid = person["uid"].as_str().unwrap();
                    assert_eq!(list["members"][uid], true, "{case}, {name}: {list:#}");
                    let address = person["emails"]["e1"]["address"].as_str().unwrap();
                    let id = person["id"].as_str().unwrap();
                    let line = shown
                        .lines()
                        .find(|line| line.contains(address))
                        .expect(&case);
                    let uid = format!("X-EVOLUTION-DEST-CONTACT-UID={id}");
                    assert!(line.contains(&uid), "{case}: {shown}");
                }
            }
        }
    }
}

/// The second person can be missing in the file.
#[test]
fn an_imported_list_keeps_the_address_of_a_member_with_the_id_of_another_one() {
    let fixture = Fixture::start();
    let eve = exported("C5", "Eve Evans", "eve@example.com");
    fixture.backend.create_contact(&eve).unwrap();
    let list = fixture.import_list(&[("C5", "eve@example.com"), ("C1", "dora@example.com")]);

    assert_eq!(fixture.list_sizes(), (1, 1));
    let shown = fixture.cached(list.as_str());
    assert!(shown.contains("dora@example.com") && shown.contains("eve@example.com"));
}

/// Dora is here, but is not in the file. The list has the `uid` of her card.
#[test]
fn an_imported_list_finds_a_member_by_its_card_when_another_one_gets_its_id() {
    for address in ["dora@example.com", ""] {
        let fixture = Fixture::start();
        let eve = exported("C5", "Eve Evans", "eve@example.com");
        let (id, _) = fixture.backend.create_contact(&eve).unwrap();
        let dora = exported("pas-id-1", "Dora Dean", "dora@example.com");
        let dora = dora.replace("FN:", "X-JMAP-UID:urn:uuid:dora\r\nFN:");
        fixture.backend.create_contact(&dora).unwrap();
        let list = list_vcard("list-1", &[("C5", "eve@example.com")]);
        let line = if address.is_empty() {
            format!("EMAIL;X-JMAP-UID=\"urn:uuid:dora\";X-EVOLUTION-DEST-CONTACT-UID={id}:{id}")
        } else {
            format!(
                "EMAIL;X-JMAP-UID=\"urn:uuid:dora\";X-EVOLUTION-DEST-CONTACT-UID={id};\
                 X-EVOLUTION-DEST-EMAIL={address}:{address}"
            )
        };
        let list = list.replace("END:VCARD", &format!("{line}\r\nEND:VCARD"));

        fixture.backend.create_contact(&list).unwrap();

        let list = fixture.card_with("Friends");
        assert_eq!(fixture.list_sizes(), (2, 0), "{address}: {list:#}");
        assert_eq!(
            list["members"]["urn:uuid:dora"], true,
            "{address}: {list:#}"
        );
    }
}

/// The second name is the server id that the contact has here.
#[test]
fn an_imported_list_that_names_a_contact_two_times_has_it_one_time() {
    let fixture = Fixture::start();
    let eve = exported("C5", "Eve Evans", "eve@example.com");
    let (id, _) = fixture.backend.create_contact(&eve).unwrap();
    fixture.import_list(&[("C5", "eve@example.com"), (&id, "eve@example.com")]);

    assert_eq!(fixture.list_sizes(), (1, 0));
}

/// In the other account, Dora has the id that a list with her address has here.
#[test]
fn an_imported_list_names_no_list_that_has_the_address_of_its_member() {
    let fixture = Fixture::start();
    let friends = fixture.import_list(&[("pas-id-1", "dora@example.com")]);
    let member = [(friends.as_str(), "dora@example.com")];
    let family = list_vcard("list-2", &member).replace("Friends", "Family");

    fixture.backend.create_contact(&family).unwrap();
    let list = fixture.card_with("Family");
    assert_eq!(list["members"].as_object().map_or(0, |all| all.len()), 0);

    let dora = exported(friends.as_str(), "Dora Dean", "dora@example.com");
    fixture.backend.create_contact(&dora).unwrap();
    fixture.run_queued_refreshes();
    let dora = fixture.card_with(r#""full":"Dora Dean""#)["uid"].clone();
    let list = fixture.card_with("Family");
    assert_eq!(list["members"][dora.as_str().unwrap()], true, "{list:#}");
}

/// The importer of Evolution ignores the error, so a second import adds nothing.
#[test]
fn a_second_import_of_the_same_contact_makes_no_second_card() {
    let fixture = Fixture::start();
    let dora = exported("other", "Dora Dean", "dora@example.com");
    let (id, _) = fixture.backend.create_contact(&dora).unwrap();

    for (name, address) in [
        ("Dora Dean", "dora@example.com"),
        ("Dora Dean", "new@example.com"),
        ("Dora Smith", "dora@example.com"),
    ] {
        let again = fixture
            .backend
            .create_contact(&exported(&id, name, address));
        assert!(again.is_err(), "{name} {address}");
    }

    assert_eq!(fixture.cards_on_the_server().len(), 1);
}

/// Another client moves a contact to a second address book, and the user moves it back.
/// Evolution then adds the contact here and deletes the one in the second address book.
#[test]
fn a_contact_that_comes_back_before_the_refresh_is_added_again() {
    let fixture = Fixture::start();
    let account_id = fixture.server.account_id();
    let dora = exported("other", "Dora Dean", "dora@example.com");
    let (id, _) = fixture.backend.create_contact(&dora).unwrap();
    fixture.run_queued_refreshes();
    let moved = fixture.backend.cached_contact_vcard(&id);
    let second = fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            account.seed_address_book("Second", false)
        });
    let books = json!({ "addressBookIds": { second.as_str(): true } });
    let first = Id::from(id.as_str());
    let client = &fixture.client;
    client.contact_update(&account_id, &first, books).unwrap();

    let (new_id, _) = fixture.backend.create_contact(&moved).unwrap();
    client.contact_destroy(&account_id, &first).unwrap();
    fixture.upload_and_refresh();

    let dora: Value = serde_json::from_str(&fixture.only_dora()).unwrap();
    assert_eq!(dora["id"], new_id.as_str());
    assert_eq!(
        dora["addressBookIds"],
        json!({ fixture.book_id.as_str(): true })
    );
    let rows = fixture.backend.cached_contacts();
    assert_eq!(rows.keys().collect::<Vec<_>>(), [&new_id]);
}

/// The server does not know a contact that it refused, but the contact is here.
#[test]
fn a_refused_new_contact_is_not_added_again_with_the_same_uid() {
    let fixture = Fixture::start();
    fixture
        .refusal
        .refuse("forbidden", "the word is not permitted");
    let uid = fixture.create_offline();
    fixture.upload_and_refresh();
    let copy = fixture.cached(uid).replace(BAD, "goodword");

    let again = fixture.backend.create_contact(&copy);

    assert_eq!(again.unwrap_err(), "Contact ID already exists");
    assert_eq!(fixture.cards_on_the_server(), [""; 0]);
}

/// With no answer from the server, the contact counts as one that is here.
#[test]
fn a_contact_that_is_here_is_not_added_again_when_the_server_does_not_answer() {
    let fixture = Fixture::start();
    let dora = exported("other", "Dora Dean", "dora@example.com");
    let (id, _) = fixture.backend.create_contact(&dora).unwrap();
    let copy = fixture.backend.cached_contact_vcard(&id);

    fixture.refusal.be_down(true);
    let again = fixture.backend.create_contact(&copy);
    fixture.refusal.be_down(false);

    assert_eq!(again.unwrap_err(), "Contact ID already exists");
    assert_eq!(fixture.cards_on_the_server().len(), 1);
}

impl Fixture {
    /// Imports a list with `members`, and gives its server id.
    fn import_list(&self, members: &[(&str, &str)]) -> Id {
        self.backend
            .create_contact(&list_vcard("list-1", members))
            .expect("the server made the list");
        Id::from(self.card_with("Friends")["id"].as_str().unwrap())
    }

    fn import(&self, uid: &str, name: &str) {
        self.backend
            .create_contact(&dora_vcard(uid).replace("Dora Dean", name))
            .expect("the server made the contact");
    }

    fn run_queued_refreshes(&self) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        // SAFETY: a live backend. The operation takes the box one time.
        unsafe {
            e_book_backend_schedule_custom_operation(
                self.backend.raw.cast(),
                ptr::null_mut(),
                Some(tell_the_test),
                Box::into_raw(Box::new(done_tx)).cast(),
                None,
            );
        }
        done_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the refresh ended");
    }

    /// The number of contacts and of plain addresses in the one list.
    fn list_sizes(&self) -> (usize, usize) {
        let list = self.card_with("Friends");
        (
            list["members"].as_object().map_or(0, |all| all.len()),
            list["muelli.github.io:bareMembers"]
                .as_array()
                .map_or(0, Vec::len),
        )
    }
}

/// The list gets all contacts in one write, with no refresh from outside.
#[test]
fn an_imported_list_gets_its_later_contacts_in_one_write() {
    let fixture = Fixture::start();
    let uids: Vec<String> = (0..5).map(|n| format!("pas-id-{n}")).collect();
    let addresses: Vec<String> = (0..5).map(|n| format!("p{n}@example.com")).collect();
    let members: Vec<(&str, &str)> = uids
        .iter()
        .zip(&addresses)
        .map(|(uid, address)| (uid.as_str(), address.as_str()))
        .collect();
    fixture.import_list(&members);
    assert_eq!(fixture.list_sizes(), (0, 5));
    for uid in &uids {
        // A push refresh can run at each time of the import.
        fixture.upload_and_refresh();
        fixture.import(uid, &format!("Person {uid}"));
    }

    fixture.run_queued_refreshes();

    assert_eq!(fixture.list_sizes(), (5, 0));
    assert_eq!(fixture.refusal.0.lock().unwrap().sets, 1 + 5 + 1);
    fixture.upload_and_refresh();
    assert_eq!(fixture.refusal.0.lock().unwrap().sets, 1 + 5 + 1);
}

/// Such a server does not keep an address that has no contact.
#[test]
fn an_imported_list_gets_its_contacts_when_the_server_refuses_vendor_properties() {
    let fixture = Fixture::start();
    fixture.refusal.0.lock().unwrap().no_vendor_properties = true;
    fixture.import_list(&[
        ("pas-id-1", "one@example.com"),
        ("pas-id-2", "two@example.com"),
    ]);
    assert_eq!(fixture.list_sizes(), (0, 0));
    fixture.import("pas-id-1", "Person One");
    fixture.import("pas-id-2", "Person Two");

    fixture.upload_and_refresh();

    assert_eq!(fixture.list_sizes(), (2, 0));
}

/// The user can also change the list before its contact comes.
#[test]
fn an_imported_list_keeps_the_edits_of_the_user() {
    let fixture = Fixture::start();
    let list = fixture.import_list(&[
        ("pas-id-1", "one@example.com"),
        ("pas-id-2", "two@example.com"),
        ("pas-id-3", "three@example.com"),
    ]);
    let patch = json!({
        "name/full": "Good Friends",
        "muelli.github.io:bareMembers": [
            { "email": "two@example.com" },
            { "email": "three@example.com" },
            { "email": "new@example.com" },
        ],
    });
    fixture
        .client
        .contact_update(&fixture.server.account_id(), &list, patch)
        .expect("the server took the change");
    fixture.import("pas-id-1", "Person One");
    fixture.import("pas-id-2", "Person Two");

    // The third contact never comes. The first refresh still waits for it.
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    let person = fixture.card_with("Person Two");
    let card = fixture.card_with("Good Friends");
    assert_eq!(
        card["members"],
        json!({ person["uid"].as_str().unwrap(): true })
    );
    let rest = card["muelli.github.io:bareMembers"].to_string();
    assert!(!rest.contains("two@example.com"), "{rest}");
    assert!(rest.contains("three@example.com") && rest.contains("new@example.com"));
}

#[test]
fn an_imported_list_gets_its_contact_after_the_server_was_unavailable() {
    let fixture = Fixture::start();
    let address = format!("{BAD}@example.com");
    fixture.import_list(&[("pas-id-1", &address)]);
    fixture.refusal.be_unavailable();
    fixture.import("pas-id-1", "Dora Dean");
    fixture.upload_and_refresh();
    assert_eq!(fixture.list_sizes(), (0, 1));
    assert_ne!(fixture.refusal.answers(), 0);
    let mut refused = fixture.refusal.0.lock().unwrap();
    (refused.error, refused.unavailable) = (None, false);
    drop(refused);

    fixture.upload_and_refresh();

    fixture.assert_dora_is_in_the_list("after the server was unavailable");
}

/// A server that refuses the write for good gets it one time.
#[test]
fn an_imported_list_that_the_server_refuses_keeps_the_address() {
    let fixture = Fixture::start();
    let address = format!("{BAD}@example.com");
    fixture.import_list(&[("pas-id-1", &address)]);
    fixture.refusal.refuse("forbidden", "");
    fixture.import("pas-id-1", "Dora Dean");
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_eq!(fixture.list_sizes(), (0, 1));
    assert_eq!(fixture.refusal.answers(), 1);
}

/// The connection goes away in the middle of the import.
#[test]
fn an_imported_list_gets_a_contact_that_was_added_offline_later() {
    let fixture = Fixture::start();
    fixture.import_list(&[(LOCAL_UIDS[0], "dora@example.com")]);
    fixture.create_offline_as(LOCAL_UIDS[0]);

    fixture.upload_and_refresh();

    fixture.assert_dora_is_in_the_list("added offline");
}

/// The first import was offline, so the cache keeps the server id of that contact.
#[test]
fn a_list_names_the_import_with_a_connection_and_not_an_earlier_offline_one() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[1]);
    fixture.upload_and_refresh();
    let first = fixture.card_with("Dora Dean");
    fixture.delete_offline(&Id::from(first["id"].as_str().unwrap()));
    fixture.upload_and_refresh();
    assert_eq!(fixture.cards_on_the_server(), [""; 0]);

    fixture
        .backend
        .create_contact(&format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{dora}\r\nFN:Dora Dean\r\nEND:VCARD\r\n"
        ))
        .expect("the server made the contact");
    fixture
        .backend
        .create_contact(&list_vcard("list-1", &[(dora, "dora@example.com")]))
        .expect("the server made the list");

    fixture.assert_dora_is_in_the_list("second import");
}

/// A file from another account can have a `UID` that is an id on this server.
#[test]
fn a_list_names_the_contact_in_the_cache_and_not_an_import_with_that_uid() {
    for offline in [false, true] {
        let fixture = Fixture::start();
        if offline {
            fixture.create_offline_as("C2");
            fixture.upload_and_refresh();
        } else {
            fixture
                .backend
                .create_contact(
                    "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:C2\r\nFN:Dora Dean\r\nEND:VCARD\r\n",
                )
                .expect("the server made the contact");
        }
        assert_eq!(fixture.add_contact("Alice Adams").as_str(), "C2");
        fixture.upload_and_refresh();

        fixture
            .backend
            .create_contact(&list_vcard("new", &[("C2", "a@example.com")]))
            .expect("the server made the list");

        let (alice, list) = (
            fixture.card_with("Alice Adams"),
            fixture.card_with("Friends"),
        );
        let alice = alice["uid"].as_str().unwrap();
        assert_eq!(list["members"][alice], true, "{offline}: {list:#}");
    }
}

/// The editor of the list was open during the upload, so it names the contact as before.
#[test]
fn a_list_that_is_saved_after_the_upload_keeps_the_contact() {
    for uid in LOCAL_UIDS {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(uid);
        fixture.upload_and_refresh();

        fixture
            .backend
            .create_contact(&list_vcard("new", &[(dora, "dora@example.com")]))
            .expect("the server made the list");

        fixture.assert_dora_is_in_the_list(uid);
    }
}

#[test]
fn a_list_waits_when_the_create_of_its_contact_gets_no_answer() {
    for fault in FAULTS_AFTER_A_CREATE {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
        let list = LIST_FIRST_OR_LAST[0];
        fixture.save_offline(&list_vcard(list, &[(dora, "dora@example.com")]), None);
        *fault(&mut fixture.refusal.0.lock().unwrap()) = true;
        for _ in 0..2 {
            fixture.upload_and_refresh();
            fixture.only_dora();
        }
        *fault(&mut fixture.refusal.0.lock().unwrap()) = false;

        fixture.upload_and_refresh();

        fixture.assert_dora_is_in_the_list("after a fault");
        assert_eq!(fixture.backend.cached_contacts().len(), 2);
    }
}

#[test]
fn a_list_waits_until_the_server_can_take_its_contact() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
    let list = LIST_FIRST_OR_LAST[0];
    fixture.save_offline(&list_vcard(list, &[(dora, "dora@example.com")]), None);
    fixture.refusal.be_unavailable();

    fixture.upload_and_refresh();

    assert_eq!(fixture.cards_on_the_server(), [""; 0]);
    assert_eq!(fixture.offline_state(list), E_OFFLINE_STATE_LOCALLY_CREATED);

    fixture.refusal.0.lock().unwrap().error = None;
    fixture.upload_and_refresh();

    fixture.assert_dora_is_in_the_list("after the server was unavailable");
}

impl Fixture {
    fn run_sql(&self, statement: &str) {
        let statement = CString::new(statement).unwrap();
        // SAFETY: a live cache and a NUL-terminated string.
        let done = unsafe {
            e_cache_sqlite_exec(
                self.backend.cache.cast(),
                statement.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(done, GTRUE, "{statement:?}");
    }

    /// Makes each write fail that marks a row as uploaded or removes it.
    fn refuse_to_change_rows(&self) {
        for event in ["UPDATE OF bdata", "DELETE"] {
            self.run_sql(&format!(
                "CREATE TRIGGER \"refuse {event}\" BEFORE {event} ON ECacheObjects \
                 BEGIN SELECT RAISE(ABORT, 'the disk is full'); END"
            ));
        }
    }

    fn permit_to_change_rows(&self) {
        for event in ["UPDATE OF bdata", "DELETE"] {
            self.run_sql(&format!("DROP TRIGGER \"refuse {event}\""));
        }
    }
}

/// The server has the contact, but its row in the cache does not show that.
#[test]
fn a_contact_gets_one_card_when_the_cache_cannot_mark_it_as_uploaded() {
    for with_list in [true, false] {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
        fixture.refuse_to_change_rows();
        if with_list {
            fixture
                .backend
                .create_contact(&list_vcard("new", &[(dora, "dora@example.com")]))
                .expect("the server made the list");
        } else {
            fixture.upload_and_refresh();
        }
        fixture.only_dora();
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_LOCALLY_CREATED);
        fixture.permit_to_change_rows();

        fixture.upload_and_refresh();

        fixture.only_dora();
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
        if with_list {
            fixture.assert_dora_is_in_the_list("the row was not marked");
        }
    }
}

/// The row shows the upload, but the cache has no server id for it, or that of an earlier import.
#[test]
fn a_contact_gets_one_card_when_the_cache_cannot_store_its_server_id() {
    for earlier in [false, true] {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
        if earlier {
            let key = CString::new(format!("jmap-created-contact:{dora}")).unwrap();
            // SAFETY: a live cache and NUL-terminated strings.
            let stored = unsafe {
                e_cache_set_key(
                    fixture.backend.cache.cast(),
                    key.as_ptr(),
                    c"gone".as_ptr(),
                    ptr::null_mut(),
                )
            };
            assert_eq!(stored, GTRUE);
        }
        fixture.run_sql(
            "CREATE TRIGGER \"refuse id\" BEFORE INSERT ON ECacheKeys \
             WHEN NEW.key LIKE '%:jmap-created-contact:%' \
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
        );
        fixture
            .backend
            .create_contact(&list_vcard("new", &[(dora, "dora@example.com")]))
            .expect("the server made the list");
        fixture.only_dora();
        fixture.run_sql("DROP TRIGGER \"refuse id\"");

        fixture.upload_and_refresh();

        fixture.only_dora();
        assert_eq!(fixture.notices(), Vec::<String>::new());
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
        fixture.assert_dora_is_in_the_list("the id was not stored");
    }
}

/// The user saves a list while the upload of its contact runs.
#[test]
fn a_list_that_is_saved_during_the_upload_makes_no_second_contact() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
    fixture.refusal.0.lock().unwrap().create_delay = Duration::from_millis(400);

    thread::scope(|scope| {
        scope.spawn(|| fixture.upload_and_refresh());
        thread::sleep(Duration::from_millis(200));
        fixture
            .backend
            .create_contact(&list_vcard("new", &[(dora, "dora@example.com")]))
            .expect("the server made the list");
    });

    fixture.assert_dora_is_in_the_list("during the upload");
}

#[test]
fn a_list_with_a_refused_contact_goes_to_the_server() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
    let list = LIST_FIRST_OR_LAST[0];
    fixture.save_offline(&list_vcard(list, &[(dora, "dora@example.com")]), None);
    fixture
        .refusal
        .refuse("forbidden", "the word is not permitted");

    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Friends", "dora@example.com"]));
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_LOCALLY_CREATED);
    assert_eq!(fixture.notices().len(), 1, "{:?}", fixture.notices());
}

/// Another client changes `id` on the server.
fn change_on_the_server(fixture: &Fixture, id: &Id) {
    let patch = json!({ "emails/e9": { "address": "new@example.com" } });
    fixture
        .client
        .contact_update(&fixture.server.account_id(), id, patch)
        .expect("the server took the change");
}

/// A push refresh uploads nothing, so it can run before the upload.
#[test]
fn a_push_refresh_keeps_an_offline_edit_that_waits_for_its_upload() {
    for full_listing in [false, true] {
        let fixture = Fixture::start();
        let alice = fixture.add_contact("Alice Adams");
        fixture.upload_and_refresh();
        fixture.edit_offline(&alice, "NOTE:goodword");
        change_on_the_server(&fixture, &alice);
        if full_listing {
            fixture.forget_the_sync_tag();
        }

        fixture.backend.refresh();

        assert!(fixture.cached(alice.as_str()).contains("goodword"));
        assert_eq!(
            fixture.offline_state(alice.as_str()),
            E_OFFLINE_STATE_LOCALLY_MODIFIED
        );

        fixture.upload_and_refresh();

        assert!(fixture.server_has(&["goodword", "new@example.com"]));
        let cached = fixture.cached(alice.as_str());
        assert!(cached.contains("goodword"), "{cached}");
        assert!(cached.contains("new@example.com"), "{cached}");
        assert_eq!(
            fixture.offline_state(alice.as_str()),
            E_OFFLINE_STATE_SYNCED
        );
    }
}

#[test]
fn a_push_refresh_keeps_an_offline_deletion_that_waits_for_its_upload() {
    for full_listing in [false, true] {
        let fixture = Fixture::start();
        let alice = fixture.add_contact("Alice Adams");
        fixture.upload_and_refresh();
        fixture.delete_offline(&alice);
        change_on_the_server(&fixture, &alice);
        if full_listing {
            fixture.forget_the_sync_tag();
        }

        fixture.backend.refresh();

        assert_eq!(
            fixture.offline_state(alice.as_str()),
            E_OFFLINE_STATE_LOCALLY_DELETED
        );

        fixture.upload_and_refresh();

        assert!(!fixture.server_has(&["Alice Adams"]));
        assert_eq!(fixture.cached(alice.as_str()), "");
    }
}

#[test]
fn a_push_refresh_leaves_the_message_about_a_deleted_contact_to_the_upload() {
    for full_listing in [false, true] {
        let fixture = Fixture::start();
        let alice = fixture.add_contact("Alice Adams");
        fixture.upload_and_refresh();
        fixture.edit_offline(&alice, "NOTE:goodword");
        fixture
            .client
            .contact_destroy(&fixture.server.account_id(), &alice)
            .expect("the server deleted the card");
        if full_listing {
            fixture.forget_the_sync_tag();
        }

        fixture.backend.refresh();
        assert!(fixture.cached(alice.as_str()).contains("goodword"));
        fixture.upload_and_refresh();

        assert_eq!(fixture.cached(alice.as_str()), "");
        let notices = fixture.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("was deleted on the server"));
    }
}

/// The server copy wins over an edit that the server refused.
#[test]
fn a_push_refresh_replaces_a_refused_edit_when_the_server_copy_changed() {
    let (fixture, [alice, ..]) = refused_with_other_changes();
    fixture.upload_and_refresh();
    change_on_the_server(&fixture, &alice);

    fixture.backend.refresh();

    let cached = fixture.cached(alice.as_str());
    assert!(cached.contains("new@example.com"), "{cached}");
    assert!(!cached.contains(BAD), "{cached}");
    assert_eq!(
        fixture.offline_state(alice.as_str()),
        E_OFFLINE_STATE_SYNCED
    );
}

/// Alice, Bob and Carol in the cache, with the account changed to `new` after that.
///
/// Zoe, Yann and Xena on the new server have the same ids and the same state.
fn with_changed_server(new: &MockServer) -> (Fixture, [Id; 3]) {
    with_changed_server_after(new, |_, _| {})
}

/// As [`with_changed_server`], with `on_the_old_server` before the change.
fn with_changed_server_after(
    new: &MockServer,
    on_the_old_server: impl FnOnce(&Fixture, &[Id; 3]),
) -> (Fixture, [Id; 3]) {
    let fixture = Fixture::start();
    let old_ids = ["Alice Adams", "Bob Brown", "Carol Clark"].map(|name| fixture.add_contact(name));
    fixture.upload_and_refresh();
    on_the_old_server(&fixture, &old_ids);
    let book_id = new.with_account_mut(new.account_id(), |account| {
        account.seed_address_book("Personal", true)
    });
    let client = Client::connect(new.origin(), Credentials::none()).expect("client connect");
    let new_ids = ["Zoe Zimmer", "Yann Young", "Xena Xu"].map(|name| {
        let card = ContactCard::simple(book_id.clone(), name, "z@example.com");
        let created = client.contact_create(&new.account_id(), &card);
        created
            .expect("the server made the card")
            .id
            .expect("an id")
    });
    assert_eq!(old_ids, new_ids, "the servers must give equal ids");
    let sync = BookSync::new(client, new.account_id(), book_id);
    // SAFETY: a live instance of `JmapBookBackend`.
    unsafe { (*fixture.backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
    (fixture, old_ids)
}

/// The JSON text of each card on `server`.
fn cards_of(server: &MockServer) -> Vec<String> {
    let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
    let cards = client.contact_cards(&server.account_id());
    cards
        .expect("the server answers")
        .iter()
        .map(|card| serde_json::to_string(card).unwrap())
        .collect()
}

/// The import gave Dora an id that names William on the new server.
#[test]
fn a_list_does_not_name_a_contact_by_its_id_on_the_old_server() {
    let new = MockServer::builder().start();
    let dora = LOCAL_UIDS[1];
    let mut old_id = String::new();
    let (fixture, _) = with_changed_server_after(&new, |fixture, _| {
        fixture
            .backend
            .create_contact(&format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{dora}\r\nFN:Dora Dean\r\nEND:VCARD\r\n"
            ))
            .expect("the old server made the contact");
        old_id = fixture.card_with("Dora Dean")["id"]
            .as_str()
            .unwrap()
            .into();
    });
    let client = Client::connect(new.origin(), Credentials::none()).expect("client connect");
    let account = new.account_id();
    let book = client.contact_cards(&account).unwrap()[0]
        .address_book_ids
        .clone()
        .unwrap();
    let book = book.into_keys().next().unwrap();
    let william = ContactCard::simple(book, "William West", "w@example.com");
    let william = client.contact_create(&account, &william).unwrap();
    assert_eq!(william.id.unwrap().as_str(), old_id);
    fixture.upload_and_refresh();

    fixture
        .backend
        .create_contact(&list_vcard("list-1", &[(dora, "dora@example.com")]))
        .expect("the new server made the list");

    let list = cards_of(&new)
        .into_iter()
        .find(|card| card.contains("Friends"));
    let list: Value = serde_json::from_str(&list.unwrap()).unwrap();
    assert_eq!(list["members"], Value::Null, "{list:#}");
}

#[test]
fn an_offline_change_for_the_old_server_changes_no_contact_on_the_new_server() {
    let new = MockServer::builder().start();
    let (fixture, [alice, bob, carol]) = with_changed_server(&new);
    let before = cards_of(&new);
    fixture.edit_offline(&alice, "NOTE:for the old server");
    fixture.delete_offline(&bob);
    let dora = fixture.create_offline();

    // A push refresh uploads nothing. The changes still wait after it.
    fixture.backend.refresh();
    assert_eq!(cards_of(&new), before);
    fixture.upload_and_refresh();

    let mut after = cards_of(&new);
    after.retain(|card| !card.contains("Dora Dean"));
    assert_eq!(after, before);
    assert_eq!(cards_of(&new).len(), 4, "Dora waits for any server");
    for (id, name) in [(&alice, "Zoe"), (&bob, "Yann"), (&carol, "Xena")] {
        assert!(fixture.cached(id.as_str()).contains(name), "{name}");
        assert_eq!(fixture.offline_state(id.as_str()), E_OFFLINE_STATE_SYNCED);
    }
    assert_eq!(fixture.cached(dora), "", "the server gave Dora an id");
    assert_eq!(
        fixture.notices(),
        ["The contact “Alice Adams” was deleted on the server, so your change to it was not saved"]
    );
}

#[test]
fn a_save_before_the_first_refresh_from_the_new_server_gives_an_error() {
    let new = MockServer::builder().start();
    let (fixture, [alice, ..]) = with_changed_server(&new);
    let before = cards_of(&new);

    let saved = fixture
        .backend
        .modify_contact(&fixture.with_line(alice.as_str(), "NOTE:for the old server"));

    assert!(saved.is_err(), "{saved:?}");
    assert_eq!(cards_of(&new), before);
}

#[test]
fn an_edit_after_a_failed_listing_changes_no_contact_on_the_new_server() {
    let new = MockServer::builder().start();
    let (fixture, [alice, bob, _]) = with_changed_server(&new);
    let before = cards_of(&new);
    // The cache commits also a refresh that fails.
    new.fail_next_method_with_status("ContactCard/get", 500);
    let refreshed = fixture.backend.refresh_with(ptr::null_mut());
    assert!(refreshed.is_err(), "{refreshed:?}");
    assert!(fixture.cached(alice.as_str()).contains("Alice"));

    fixture.edit_offline(&alice, "NOTE:for the old server");
    fixture.delete_offline(&bob);
    fixture.upload_and_refresh();

    assert_eq!(cards_of(&new), before);
    assert!(fixture.cached(alice.as_str()).contains("Zoe"));
    assert!(fixture.cached(bob.as_str()).contains("Yann"));
}

#[test]
fn a_refused_edit_for_the_old_server_changes_no_contact_on_the_new_server() {
    let new = MockServer::builder().start();
    let (fixture, [alice, ..]) = with_changed_server_after(&new, |fixture, [alice, ..]| {
        fixture.edit_offline(alice, &format!("NOTE:{BAD}"));
        fixture.refusal.refuse("invalidProperties", "");
        fixture.upload_and_refresh();
        assert_the_edit_of_alice_waits(fixture, alice);
    });
    let before = cards_of(&new);

    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_eq!(cards_of(&new), before);
    assert!(fixture.cached(alice.as_str()).contains("Zoe"));
}

#[test]
fn an_edit_after_the_first_listing_goes_to_the_new_server() {
    let new = MockServer::builder().start();
    let (fixture, [alice, ..]) = with_changed_server(&new);
    fixture.upload_and_refresh();

    fixture.edit_offline(&alice, "NOTE:for the new server");
    fixture.upload_and_refresh();

    let cards = cards_of(&new);
    let has_the_edit = |card: &String| card.contains("Zoe") && card.contains("for the new server");
    assert!(cards.iter().any(has_the_edit), "{cards:#?}");
    assert_eq!(fixture.notices(), [""; 0]);
}

/// Saves the edit `vcard` as a client does it, with `text` in place of `BAD`.
fn correct_online(fixture: &Fixture, vcard: &str, text: &str) {
    fixture
        .backend
        .modify_contact(&vcard.replace(BAD, text))
        .expect("the server took the edit");
}

/// The editor of a new contact is open when the computer goes online.
#[test]
fn an_edit_during_the_upload_of_its_contact_makes_no_second_contact() {
    for uid in LOCAL_UIDS {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(uid);
        let vcard = fixture.cached(dora);
        fixture.refusal.0.lock().unwrap().create_delay = Duration::from_millis(400);

        thread::scope(|scope| {
            scope.spawn(|| fixture.upload_and_refresh());
            thread::sleep(Duration::from_millis(200));
            correct_online(&fixture, &vcard, "corrected");
        });
        fixture.upload_and_refresh();

        assert!(fixture.only_dora().contains("corrected"), "{uid}");
        assert_eq!(fixture.backend.cached_contacts().len(), 1, "{uid}");
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
    }
}

/// The editor of a new contact stays open until EDS replaced the row.
#[test]
fn an_edit_after_the_upload_of_its_contact_changes_the_uploaded_contact() {
    for uid in LOCAL_UIDS {
        for connected in [true, false] {
            let fixture = Fixture::start();
            let dora = fixture.create_offline_as(uid);
            let vcard = fixture.cached(dora);
            fixture.upload_and_refresh();
            assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
            let id = Id::from(fixture.card_with("Dora Dean")["id"].as_str().unwrap());
            change_on_the_server(&fixture, &id);
            fixture.upload_and_refresh();
            if !connected {
                fixture.set_online(false);
            }

            correct_online(&fixture, &vcard, "corrected");
            if !connected {
                fixture.set_online(true);
            }
            fixture.upload_and_refresh();

            let dora = fixture.only_dora();
            assert!(dora.contains("corrected"), "{uid}, {connected}: {dora}");
            assert!(
                dora.contains("new@example.com"),
                "{uid}, {connected}: {dora}"
            );
            assert_eq!(fixture.backend.cached_contacts().len(), 1, "{uid}");
            assert_eq!(fixture.notices(), [""; 0]);
        }
    }
}

/// The cache keeps only some server versions. Without the version of the upload, the changes
/// of another client look like changes of the user.
#[test]
fn an_edit_long_after_the_upload_of_its_contact_undoes_no_change_of_another_client() {
    for changes in 1..7 {
        for connected in [true, false] {
            let fixture = Fixture::start();
            let vcard = fixture.cached(fixture.create_offline_as(LOCAL_UIDS[0]));
            fixture.upload_and_refresh();
            let id = Id::from(fixture.card_with("Dora Dean")["id"].as_str().unwrap());
            let addresses = (0..changes).map(|n| format!("x{n}@example.com"));
            for (n, address) in addresses.clone().enumerate() {
                let patch = json!({ format!("emails/x{n}"): { "address": address } });
                fixture
                    .client
                    .contact_update(&fixture.server.account_id(), &id, patch)
                    .expect("the server took the change");
                fixture.upload_and_refresh();
            }
            fixture.set_online(connected);

            let saved = fixture
                .backend
                .modify_contact(&vcard.replace(BAD, "corrected"));
            fixture.set_online(true);
            fixture.upload_and_refresh();

            let case = format!("{changes}, {connected}, {saved:?}");
            let card = fixture.card_with("Dora Dean").to_string();
            for address in addresses {
                assert!(card.contains(&address), "{case}: {address} in {card}");
            }
            let told = saved.is_err() || !fixture.notices().is_empty();
            assert_ne!(card.contains("corrected"), told, "{case}: {card}");
            assert_eq!(told, changes > 2, "{case}");
        }
    }
}

/// An offline edit puts the photo into a file. EDS deletes this file with the row, but the
/// editor still names it.
#[test]
fn an_edit_after_the_upload_of_its_contact_keeps_the_photo() {
    for (edited_before, removed_elsewhere) in [(false, false), (true, false), (true, true)] {
        let fixture = Fixture::start();
        fixture.set_online(false);
        let (uid, _) = fixture
            .backend
            .create_contact(&format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:local-1\r\nFN:Dora Dean\r\nNOTE:{BAD}\r\n\
                 PHOTO;ENCODING=b;TYPE=png:iVBORw0KGgo=\r\nEND:VCARD\r\n"
            ))
            .expect("the contact waits offline");
        if edited_before {
            correct_online(&fixture, &fixture.cached(&uid), &format!("{BAD} again"));
        }
        let vcard = fixture.cached(&uid);
        assert_eq!(vcard.contains("file://"), edited_before, "{vcard}");
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let before = fixture.card_with("Dora Dean");
        assert!(before["media"].is_object(), "{before:#}");
        if removed_elsewhere {
            let id = Id::from(before["id"].as_str().unwrap());
            fixture
                .client
                .contact_update(&fixture.server.account_id(), &id, json!({ "media": null }))
                .expect("the server took the change");
            fixture.upload_and_refresh();
        }

        correct_online(&fixture, &vcard, "corrected");

        let after = fixture.card_with("Dora Dean");
        assert!(after.to_string().contains("corrected"), "{after:#}");
        let expected = if removed_elsewhere {
            &Value::Null
        } else {
            &before["media"]
        };
        assert_eq!(&after["media"], expected, "{after:#}");
        let id = after["id"].as_str().unwrap();
        assert_eq!(fixture.cached(id).contains("PHOTO"), !removed_elsewhere);
    }
}

/// The editor of a new contact list stays open until EDS replaced the row.
#[test]
fn an_edit_after_the_upload_of_its_list_changes_the_uploaded_list() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
    let list = LIST_FIRST_OR_LAST[0];
    fixture.save_offline(&list_vcard(list, &[(dora, "dora@example.com")]), None);
    let vcard = fixture.cached(list);
    fixture.upload_and_refresh();

    fixture
        .backend
        .modify_contact(&vcard.replace("Friends", "Best Friends"))
        .expect("the server took the edit");

    fixture.assert_dora_is_in_the_list("after the upload");
    assert!(fixture.server_has(&["Best Friends"]));
    assert_eq!(fixture.backend.cached_contacts().len(), 2);
}

/// The user imports a file again offline, and edits the second copy.
#[test]
fn an_edit_of_a_second_import_changes_no_earlier_contact_with_the_same_uid() {
    for uid in LOCAL_UIDS {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(uid);
        fixture.upload_and_refresh();
        let earlier = fixture.only_dora();
        fixture.create_offline_as(uid);

        correct_online(&fixture, &fixture.cached(dora), "corrected");
        fixture.upload_and_refresh();

        let cards = fixture.cards_on_the_server();
        assert_eq!(cards.len(), 2, "{uid}: {cards:#?}");
        assert!(cards.contains(&earlier), "{uid}: {cards:#?}");
    }
}

/// The editor shows a contact of the server that another client deleted. A file had a
/// different contact with the same `UID`.
#[test]
fn an_edit_of_a_deleted_contact_changes_no_import_that_had_its_id_as_uid() {
    let fixture = Fixture::start();
    fixture.add_contact("Alice Adams");
    let bob = fixture.add_contact("Bob Brown");
    fixture.upload_and_refresh();
    let shown = fixture.cached(bob.as_str());
    fixture
        .client
        .contact_destroy(&fixture.server.account_id(), &bob)
        .expect("the server deleted the card");
    fixture.upload_and_refresh();
    let uid: &'static str = bob.as_str().to_owned().leak();
    fixture.create_offline_as(uid);
    fixture.upload_and_refresh();
    let before = fixture.cards_on_the_server();

    let saved = fixture
        .backend
        .modify_contact(&shown.replace("Bob Brown", "Bob Green"));

    assert!(saved.is_err(), "{saved:?}");
    assert_eq!(fixture.cards_on_the_server(), before);
}

#[test]
fn an_upload_during_an_edit_of_its_contact_does_not_undo_the_edit() {
    for uid in LOCAL_UIDS {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(uid);
        let vcard = fixture.cached(dora);
        fixture.refusal.0.lock().unwrap().create_delay = Duration::from_millis(400);

        thread::scope(|scope| {
            scope.spawn(|| correct_online(&fixture, &vcard, "corrected"));
            thread::sleep(Duration::from_millis(200));
            fixture.upload_and_refresh();
        });
        fixture.upload_and_refresh();

        assert!(fixture.only_dora().contains("corrected"), "{uid}");
        assert_eq!(fixture.backend.cached_contacts().len(), 1, "{uid}");
        assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_UNKNOWN);
    }
}

impl Fixture {
    /// Runs the save of an upload for the new contact `vcard`. Gives its server id.
    fn upload_only(&self, vcard: &str) -> Option<String> {
        let (mut id, mut extra, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        // SAFETY: a live backend, a contact that this function owns, and valid out pointers.
        unsafe {
            let contact = marshal::contact_from_vcard(vcard);
            let ok = e_book_meta_backend_save_contact_sync(
                self.backend.raw,
                GFALSE,
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                contact,
                ptr::null(),
                0,
                &mut id,
                &mut extra,
                ptr::null_mut(),
                &mut error,
            );
            marshal::contact_unref(contact);
            common::live::assert_no_gerror(error, "e_book_meta_backend_save_contact_sync");
            assert_eq!(ok, GTRUE);
            drop(take_string(extra));
            take_string(id)
        }
    }
}

/// Uploads Dora, and stops as if EDS ended before it removed her row.
fn upload_and_keep_the_row(uid: &'static str) -> (Fixture, Id) {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(uid);
    let id = fixture.upload_only(&fixture.cached(dora));
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_LOCALLY_CREATED);
    (fixture, Id::new(id.expect("the server gave an id")))
}

/// EDS read the row for the upload, and then the user deleted the contact.
#[test]
fn an_upload_of_a_row_that_is_gone_makes_no_contact() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
    let vcard = fixture.cached(dora);
    let uid = CString::new(dora).unwrap();
    // SAFETY: a live cache and a NUL-terminated string.
    let removed = unsafe {
        e_book_cache_remove_contact(
            fixture.backend.cache,
            uid.as_ptr(),
            0,
            E_CACHE_IS_OFFLINE,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(removed, GTRUE);

    assert_eq!(fixture.upload_only(&vcard), None);

    assert_eq!(fixture.cards_on_the_server(), [""; 0]);
}

#[test]
fn a_row_that_stayed_after_its_upload_changes_nothing_on_the_server() {
    for uid in LOCAL_UIDS {
        let (fixture, id) = upload_and_keep_the_row(uid);
        let patch = json!({ "name/full": "Dora Dean-Smith", "notes": null });
        fixture
            .client
            .contact_update(&fixture.server.account_id(), &id, patch)
            .expect("the server took the change");

        fixture.upload_and_refresh();

        let dora = fixture.only_dora();
        assert!(
            dora.contains("Dora Dean-Smith") && !dora.contains(BAD),
            "{dora}"
        );
        assert_eq!(fixture.backend.cached_contacts().len(), 1, "{uid}");
        assert_eq!(fixture.offline_state(uid), E_OFFLINE_STATE_UNKNOWN);
    }
}

#[test]
fn an_offline_edit_of_a_row_that_stayed_after_its_upload_goes_to_the_same_card() {
    for uid in LOCAL_UIDS {
        let (fixture, id) = upload_and_keep_the_row(uid);
        change_on_the_server(&fixture, &id);
        let edited = fixture.cached(uid).replace(BAD, "corrected");
        fixture.save_offline(&edited, fixture.backend.cached_extra(uid).as_deref());

        fixture.upload_and_refresh();

        let dora = fixture.only_dora();
        assert!(dora.contains("corrected"), "{dora}");
        assert!(dora.contains("new@example.com"), "{dora}");
        assert_eq!(fixture.backend.cached_contacts().len(), 1, "{uid}");
    }
}

#[test]
fn a_row_that_stayed_goes_when_another_client_deleted_its_card() {
    let (fixture, id) = upload_and_keep_the_row(LOCAL_UIDS[0]);
    fixture
        .client
        .contact_destroy(&fixture.server.account_id(), &id)
        .expect("the server deleted the card");

    fixture.upload_and_refresh();

    assert_eq!(fixture.cards_on_the_server(), [""; 0]);
    assert_eq!(fixture.backend.cached_contacts().len(), 0);
}

/// A copy of a contact of a local address book has the same uid each time.
#[test]
fn a_second_copy_with_the_same_uid_after_a_deletion_is_a_new_contact() {
    let fixture = Fixture::start();
    let uid = "pas-id-0123456789abcdef0123456789abcdef01234567";
    fixture.create_offline_as(uid);
    fixture.upload_and_refresh();
    let id = Id::new(fixture.card_with("Dora Dean")["id"].as_str().unwrap());
    fixture
        .client
        .contact_destroy(&fixture.server.account_id(), &id)
        .expect("the server deleted the card");
    fixture.upload_and_refresh();

    fixture.create_offline_as(uid);
    fixture.upload_and_refresh();

    fixture.only_dora();
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
}

/// The user added the contact to the list before the refresh did.
#[test]
fn a_member_that_names_a_contact_stays_as_it_is() {
    let member = |id: &str| marshal::ListMember {
        uid: id.to_owned(),
        name: None,
        address: "dora@example.com".to_owned(),
        card_uid: None,
        address_is_kept: id != "C1",
        is_unique: false,
    };
    let list = list_vcard("list-1", &[("C1", "dora@example.com")]);
    assert_eq!(
        marshal::name_members(&list, &[member("C1"), member("C2")]),
        None
    );
}

/// The editor of the list was open when the refresh gave the list its contacts.
#[test]
fn a_member_that_the_user_removes_after_the_refresh_does_not_stay() {
    for (removed, left) in [("one@example.com", 1), ("@example.com", 0)] {
        let fixture = Fixture::start();
        let list = fixture.import_list(&[
            ("pas-id-1", "one@example.com"),
            ("pas-id-2", "two@example.com"),
        ]);
        let shown = fixture.cached(list.as_str()).replace("\r\n ", "");
        fixture.import("pas-id-1", "Person One");
        fixture.import("pas-id-2", "Person Two");
        fixture.upload_and_refresh();
        assert_eq!(fixture.list_sizes(), (2, 0));

        let lines = shown.lines().filter(|line| !line.contains(removed));
        let edited: String = lines.map(|line| format!("{line}\r\n")).collect();
        fixture
            .backend
            .modify_contact(&edited)
            .expect("the server took the edit");

        assert_eq!(fixture.list_sizes(), (left, 0), "{removed}");
        let kept = fixture.card_with("Person Two")["uid"].clone();
        let members = &fixture.card_with("Friends")["members"];
        assert_eq!(members[kept.as_str().unwrap()] == true, left == 1);
    }
}

impl Fixture {
    /// Deletes the contacts `uids` as a client does it, with a connection.
    fn delete(&self, uids: &[&str]) -> Result<(), String> {
        let uids: Vec<_> = uids.iter().map(|uid| CString::new(*uid).unwrap()).collect();
        let mut array: Vec<_> = uids.iter().map(|uid| uid.as_ptr()).collect();
        array.push(ptr::null());
        let (mut removed, mut error) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: a live backend, a NULL-terminated array and writable out-parameters.
        // This function owns the list and the error.
        unsafe {
            let ok = e_book_backend_sync_remove_contacts(
                self.backend.raw.cast::<EBookBackendSync>(),
                array.as_ptr().cast(),
                0,
                &mut removed,
                ptr::null_mut(),
                &mut error,
            );
            g_slist_free_full(removed, Some(g_free));
            assert_eq!(ok != GFALSE, error.is_null());
            let Some(failure) = error.as_ref() else {
                return Ok(());
            };
            let message = read_string(failure.message).unwrap_or_default();
            g_error_free(error);
            Err(message)
        }
    }

    fn assert_dora_is_gone(&self) {
        for _ in 0..2 {
            assert_eq!(self.cards_on_the_server(), [""; 0]);
            assert!(self.backend.cached_contacts().is_empty());
            self.upload_and_refresh();
        }
    }
}

#[test]
fn a_new_contact_that_the_user_deletes_during_its_upload_stays_deleted() {
    for uid in LOCAL_UIDS {
        let fixture = Fixture::start();
        let dora = fixture.create_offline_as(uid);
        let vcard = fixture.cached(dora);
        fixture.refusal.0.lock().unwrap().create_delay = Duration::from_millis(400);

        let (id, deleted) = thread::scope(|scope| {
            let upload = scope.spawn(|| fixture.upload_only(&vcard));
            thread::sleep(Duration::from_millis(200));
            let deleted = fixture.delete(&[dora]);
            (upload.join().unwrap(), deleted)
        });

        assert_eq!(deleted, Ok(()));
        // Else EDS stores the server copy, and can do so after the deletion.
        assert_eq!(id, None);
        fixture.assert_dora_is_gone();
    }
}

/// The save made the card, and EDS did not remove the row yet.
#[test]
fn a_new_contact_that_the_user_deletes_after_its_upload_stays_deleted() {
    for (uid, has_the_server_copy) in [(LOCAL_UIDS[0], false), (LOCAL_UIDS[1], true)] {
        let (fixture, id) = upload_and_keep_the_row(uid);
        if has_the_server_copy {
            let copy = fixture.cached(uid).replace(uid, id.as_str());
            fixture.put(&copy, None, E_CACHE_IS_ONLINE);
        }

        assert_eq!(fixture.delete(&[uid]), Ok(()));

        fixture.assert_dora_is_gone();
    }
}

#[test]
fn a_refused_deletion_of_uploaded_contacts_gives_the_error_to_the_client() {
    let (fixture, _) = upload_and_keep_the_row(LOCAL_UIDS[0]);
    fixture.create_offline_as(LOCAL_UIDS[1]);
    fixture.upload_only(&fixture.cached(LOCAL_UIDS[1]));
    fixture.refusal.refuse("forbidden", "locked");
    fixture.refusal.0.lock().unwrap().deletes = true;

    let deleted = fixture.delete(&LOCAL_UIDS);

    let reason = deleted.expect_err("the server refuses the deletion");
    assert!(reason.contains("locked"), "{reason}");
    assert_eq!(fixture.refusal.answers(), 2);
    // The cards are on the server, so the user sees them again.
    fixture.upload_and_refresh();
    assert_eq!(fixture.backend.cached_contacts().len(), 2);
}

/// The user imports a contact again and deletes this copy before it reaches the server.
#[test]
fn the_deletion_of_a_new_contact_keeps_an_earlier_contact_with_the_same_uid() {
    for uid in LOCAL_UIDS {
        let fixture = Fixture::start();
        fixture.create_offline_as(uid);
        fixture.upload_and_refresh();
        let before = fixture.cards_on_the_server();
        assert_eq!(before.len(), 1);

        fixture.create_offline_as(uid);

        assert_eq!(fixture.delete(&[uid]), Ok(()));
        assert_eq!(fixture.cards_on_the_server(), before);
    }
}

impl Fixture {
    /// Uploads the offline contact `uid`, and the user deletes it at the same time.
    fn delete_during_upload(&self, uid: &str) {
        let vcard = self.cached(uid);
        self.refusal.0.lock().unwrap().create_delay = Duration::from_millis(400);
        thread::scope(|scope| {
            let upload = scope.spawn(|| self.upload_only(&vcard));
            thread::sleep(Duration::from_millis(200));
            assert_eq!(self.delete(&[uid]), Ok(()));
            assert_eq!(upload.join().unwrap(), None);
        });
        self.refusal.0.lock().unwrap().create_delay = Duration::ZERO;
    }
}

/// The list keeps the address, and gets the contact when the user imports it again.
#[test]
fn an_imported_list_still_waits_after_its_contact_is_deleted_during_the_upload() {
    for uid in LOCAL_UIDS {
        for no_vendor_properties in [false, true] {
            let fixture = Fixture::start();
            fixture.refusal.0.lock().unwrap().no_vendor_properties = no_vendor_properties;
            fixture.import_list(&[(uid, "dora@example.com")]);
            fixture.create_offline_as(uid);

            fixture.delete_during_upload(uid);
            fixture.upload_and_refresh();

            let kept = usize::from(!no_vendor_properties);
            assert_eq!(fixture.list_sizes(), (0, kept), "{uid}");
            assert_eq!(fixture.cards_on_the_server().len(), 1);
            fixture.import(uid, "Dora Dean");
            fixture.upload_and_refresh();
            fixture.assert_dora_is_in_the_list(uid);
        }
    }
}

#[test]
fn a_list_that_the_user_deletes_during_its_upload_gets_no_contact() {
    let fixture = Fixture::start();
    let list = LOCAL_UIDS[0];
    fixture.save_offline(&list_vcard(list, &[("pas-id-1", "dora@example.com")]), None);

    fixture.delete_during_upload(list);
    fixture.import("pas-id-1", "Dora Dean");
    fixture.upload_and_refresh();

    assert_eq!(fixture.cards_on_the_server().len(), 1);
    fixture.card_with("Dora Dean");
}

/// The user imports a file, deletes its contacts, and imports the file again.
#[test]
fn a_list_that_is_imported_again_gets_the_new_contact() {
    for uid in IMPORTED_UIDS {
        for list_first in [false, true] {
            for offline in [false, true] {
                let case = format!("{uid}, list first: {list_first}, offline: {offline}");
                let fixture = Fixture::start();
                if offline {
                    fixture.save_offline(&dora_vcard(uid), None);
                } else {
                    fixture.import(uid, "Dora Dean");
                }
                fixture.upload_and_refresh();
                let old = fixture.card_with("Dora Dean");
                assert_eq!(fixture.delete(&[old["id"].as_str().unwrap()]), Ok(()));
                assert_eq!(fixture.cards_on_the_server(), [""; 0], "{case}");

                let list = list_vcard("list-1", &[(uid, "dora@example.com")]);
                let mut file = [dora_vcard(uid), list];
                if list_first {
                    file.reverse();
                }
                for entry in file {
                    fixture.backend.create_contact(&entry).expect(&case);
                }
                fixture.upload_and_refresh();

                fixture.assert_dora_is_in_the_list(&case);
            }
        }
    }
}

/// An earlier address book process uploaded the contact, so only the cache has its id.
#[test]
fn a_list_names_a_contact_that_an_earlier_process_uploaded() {
    for deleted in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.add_contact("Dora Dean");
        fixture.upload_and_refresh();
        let value = CString::new(id.as_str()).unwrap();
        // SAFETY: a live cache and NUL-terminated strings.
        let stored = unsafe {
            e_cache_set_key(
                fixture.backend.cache.cast(),
                c"jmap-created-contact:old".as_ptr(),
                value.as_ptr(),
                ptr::null_mut(),
            )
        };
        assert_eq!(stored, GTRUE);
        if deleted {
            assert_eq!(fixture.delete(&[id.as_str()]), Ok(()));
        }

        fixture.import_list(&[("old", "a@example.com")]);

        assert_eq!(fixture.list_sizes(), if deleted { (0, 1) } else { (1, 0) });
    }
}

/// A new contact that reached the server, but the answer of the server got lost.
fn new_contact_with_a_lost_answer() -> (Fixture, &'static str) {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
    fixture.refusal.lose_create_answers(true);
    fixture.upload_and_refresh();
    fixture.refusal.lose_create_answers(false);
    fixture.only_dora();
    assert_eq!(fixture.offline_state(dora), E_OFFLINE_STATE_LOCALLY_CREATED);
    (fixture, dora)
}

#[test]
fn a_new_contact_with_a_lost_answer_that_the_user_deletes_stays_deleted() {
    for is_down in [false, true] {
        let (fixture, dora) = new_contact_with_a_lost_answer();
        let alice = fixture.add_contact("Alice Adams");
        fixture.refusal.be_down(is_down);

        let deleted = fixture.delete(&[dora]);

        // EDS drops a refresh while the one that the deletion started still runs.
        fixture.upload_and_refresh();
        fixture.refusal.be_down(false);
        fixture.upload_and_refresh();
        assert_eq!(deleted, Ok(()), "down: {is_down}");
        let cards = fixture.cards_on_the_server();
        assert_eq!(cards.len(), 1, "down: {is_down}: {cards:#?}");
        assert!(fixture.server_has(&["Alice Adams"]));
        let cached = fixture.backend.cached_contacts();
        assert_eq!(cached.len(), 1, "down: {is_down}");
        assert!(!fixture.cached(alice.as_str()).is_empty());
        // The work is done, so a later refresh does not look for the contact.
        let queries = || fixture.refusal.0.lock().unwrap().uid_queries;
        let before = queries();
        fixture.upload_and_refresh();
        assert_eq!(queries(), before, "down: {is_down}");
    }
}

#[test]
fn an_import_with_a_lost_answer_that_the_user_deletes_stays_deleted() {
    for edited in [false, true] {
        let fixture = Fixture::start();
        fixture.add_older("Someone Older");
        let dora = fixture.import_with_a_lost_answer();
        if edited {
            fixture.correct_offline(dora);
        }

        assert_eq!(fixture.delete(&[dora]), Ok(()));
        fixture.upload_and_refresh();
        fixture.upload_and_refresh();

        assert!(fixture.server_has(&["Someone Older"]));
        let cards = fixture.cards_on_the_server();
        assert_eq!(cards.len(), 1, "edited: {edited}: {cards:#?}");
        assert_eq!(fixture.backend.cached_contacts().len(), 1);
    }
}

/// The deletion still waits when the user adds the contact again.
#[test]
fn a_deleted_import_that_the_user_adds_again_stays() {
    for online in [false, true] {
        let fixture = Fixture::start();
        let dora = fixture.import_with_a_lost_answer();
        let text = fixture.cached(dora);
        let id_of = |card: String| serde_json::from_str::<Value>(&card).unwrap()["id"].clone();
        let deleted = id_of(fixture.only_dora());
        fixture.refusal.be_down(true);
        assert_eq!(fixture.delete(&[dora]), Ok(()));
        fixture.upload_and_refresh();

        if online {
            fixture.refusal.be_down(false);
            // No refresh runs before this save.
            fixture.backend.create_contact(&text).unwrap();
        } else {
            fixture.create_offline_as(dora);
            fixture.refusal.be_down(false);
        }
        fixture.upload_and_refresh();
        fixture.upload_and_refresh();

        // A second card with the same text could go in place of the deleted one.
        assert_eq!(id_of(fixture.only_dora()), deleted, "{online}");
        assert_eq!(fixture.backend.cached_contacts().len(), 1, "{online}");
        // SAFETY: a live cache.
        let notes = unsafe { deleted_creates::all(fixture.backend.cache.cast()) };
        assert_eq!(notes, []);
    }
}

#[test]
fn a_new_contact_that_the_user_deletes_while_its_answer_gets_lost_stays_deleted() {
    let fixture = Fixture::start();
    let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
    fixture.refusal.lose_create_answers(true);
    fixture.refusal.0.lock().unwrap().create_delay = Duration::from_millis(400);

    let deleted = thread::scope(|scope| {
        scope.spawn(|| fixture.upload_and_refresh());
        thread::sleep(Duration::from_millis(200));
        fixture.delete(&[dora])
    });
    fixture.upload_and_refresh();

    assert_eq!(deleted, Ok(()));
    fixture.assert_dora_is_gone();
}

#[test]
fn a_deletion_after_a_lost_answer_starts_a_refresh_that_removes_the_contact() {
    let (fixture, dora) = new_contact_with_a_lost_answer();

    assert_eq!(fixture.delete(&[dora]), Ok(()));

    let is_gone = (0..100).any(|_| {
        thread::sleep(Duration::from_millis(50));
        fixture.cards_on_the_server().is_empty()
    });
    assert!(is_gone);
}

/// A push refresh uploads nothing, so it shows the server copy beside the new contact.
#[test]
fn the_deletion_of_a_new_contact_keeps_the_server_copy_that_the_user_sees() {
    let (fixture, dora) = new_contact_with_a_lost_answer();
    fixture.backend.refresh();
    assert_eq!(fixture.backend.cached_contacts().len(), 2);

    assert_eq!(fixture.delete(&[dora]), Ok(()));
    fixture.upload_and_refresh();

    fixture.only_dora();
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
}

/// Who edits the server copy of a new contact whose answer got lost.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Editor {
    UserOnline,
    UserOffline,
    OtherClient,
}

/// The next try must not write the old content of the new contact over that edit.
#[test]
fn a_new_contact_with_a_lost_answer_keeps_an_edit_of_its_server_copy() {
    for editor in [Editor::UserOnline, Editor::UserOffline, Editor::OtherClient] {
        for is_changed_here in [false, true] {
            let (fixture, dora) = new_contact_with_a_lost_answer();
            let account = fixture.server.account_id();
            let copy = fixture.client.contact_cards(&account).unwrap()[0]
                .id
                .clone()
                .unwrap();
            if editor == Editor::OtherClient {
                let title = json!({"titles": {"t": {"name": "Captain"}}});
                fixture
                    .client
                    .contact_update(&account, &copy, title)
                    .unwrap();
            } else {
                fixture.backend.refresh();
                assert_eq!(fixture.backend.cached_contacts().len(), 2);
            }
            if editor == Editor::UserOnline {
                let edited = fixture.with_line(copy.as_str(), "TITLE:Captain");
                fixture.backend.modify_contact(&edited).unwrap();
            }
            if editor == Editor::UserOffline {
                fixture.edit_offline(&copy, "TITLE:Captain");
            }
            if is_changed_here {
                fixture.save_offline(&fixture.with_line(dora, "NICKNAME:Dodo"), None);
            }
            fixture.upload_and_refresh();
            fixture.upload_and_refresh();

            // EDS uploads the last change first. If the edit of the copy still waits, the new
            // contact gets a card of its own.
            let is_apart = editor == Editor::UserOffline && is_changed_here;
            let cards = fixture.cards_on_the_server();
            let case = format!("{editor:?} {is_changed_here}: {cards:#?}");
            assert_eq!(cards.len(), 1 + usize::from(is_apart), "{case}");
            assert_eq!(
                fixture.backend.cached_contacts().len(),
                cards.len(),
                "{case}"
            );
            assert!(fixture.server_has(&["Captain"]), "{case}");
            assert_eq!(fixture.server_has(&["Dodo"]), is_changed_here, "{case}");
        }
    }
}

/// The user edits both rows. Stalwart refuses a second card with the same `uid`, so the new
/// contact waits until the edit of the first card is on the server.
#[test]
fn a_new_contact_whose_second_card_the_server_refuses_joins_the_first_card() {
    let (fixture, dora) = new_contact_with_a_lost_answer();
    fixture.backend.refresh();
    let rows = fixture.backend.cached_contacts();
    let copy = rows.keys().find(|uid| *uid != dora).expect("two rows");
    fixture.edit_offline(&Id::from(copy.as_str()), "TITLE:Captain");
    fixture.save_offline(&fixture.with_line(dora, "NICKNAME:Dodo"), None);
    // This refuses each create here, because the new contact has the word in its note.
    fixture
        .refusal
        .refuse("invalidProperties", "the UID exists");
    fixture.upload_and_refresh();
    assert_eq!(fixture.refusal.answers(), 1);
    fixture.upload_and_refresh();

    let card = fixture.only_dora();
    assert!(card.contains("Captain") && card.contains("Dodo"), "{card}");
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
}

/// The user changes the new contact between the tries. The server can have each version.
#[test]
fn a_new_contact_with_two_lost_answers_gets_its_last_content() {
    for second_arrives in [false, true] {
        for last in ["Second", "First", ""] {
            let (fixture, dora) = new_contact_with_a_lost_answer();
            let with_title = |title: &str| {
                let vcard = fixture.backend.cached_contact_vcard(dora);
                let mut lines: Vec<_> = vcard.lines().collect();
                lines.retain(|line| !line.starts_with("TITLE") && *line != "END:VCARD");
                let title = match title {
                    "" => String::new(),
                    title => format!("TITLE:{title}\r\n"),
                };
                format!("{}\r\n{title}END:VCARD\r\n", lines.join("\r\n"))
            };
            let id = fixture
                .client
                .contact_cards(&fixture.server.account_id())
                .unwrap()[0]
                .id
                .clone()
                .unwrap();
            let on_the_server = |title: &str| {
                let title = json!({"titles": {"TITLE-1": {"name": title}}});
                let account = fixture.server.account_id();
                fixture.client.contact_update(&account, &id, title).unwrap();
            };
            // These tries do not arrive. Below, the server can get the text of one of them.
            let tries: &[&str] = match last {
                "" => &["Second"],
                _ => &["First", "Second"],
            };
            fixture.refusal.be_down(true);
            for title in tries {
                fixture.save_offline(&with_title(title), None);
                fixture.upload_and_refresh();
            }
            fixture.refusal.be_down(false);
            on_the_server(if second_arrives { "Second" } else { tries[0] });

            fixture.save_offline(&with_title(last), None);
            fixture.upload_and_refresh();
            fixture.upload_and_refresh();

            let card = fixture.only_dora();
            let title = serde_json::from_str::<Value>(&card).unwrap()["titles"].clone();
            let names: Vec<_> = title
                .as_object()
                .into_iter()
                .flat_map(|all| all.values())
                .collect();
            let wanted: Vec<_> = Some(last)
                .filter(|last| !last.is_empty())
                .into_iter()
                .collect();
            assert_eq!(
                names
                    .iter()
                    .map(|title| title["name"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                wanted,
                "{second_arrives}: {card}"
            );
            assert_eq!(fixture.backend.cached_contacts().len(), 1);
        }
    }
}

/// The cache keeps only some of the versions that the tries sent.
#[test]
fn a_new_contact_with_many_tries_keeps_an_early_change() {
    let (fixture, dora) = new_contact_with_a_lost_answer();
    fixture.refusal.be_down(true);
    fixture.save_offline(&fixture.with_line(dora, "NICKNAME:Dodo"), None);
    for number in 0..6 {
        let phone = format!("TEL;TYPE=HOME:+49 30 {number}");
        fixture.save_offline(&fixture.with_line(dora, &phone), None);
        fixture.upload_and_refresh();
    }
    fixture.refusal.be_down(false);
    fixture.upload_and_refresh();

    let card = fixture.only_dora();
    assert!(card.contains("Dodo"), "{card}");
    assert!(
        (0..6).all(|number| card.contains(&format!("+49 30 {number}"))),
        "{card}"
    );
}

/// The user adds a contact with a connection, and the answer gets lost. The contact shows,
/// and the server refuses an edit of it. Then the user clicks Save in the first window again.
#[test]
fn a_second_try_to_add_a_contact_keeps_a_refused_edit_of_its_server_copy() {
    let fixture = Fixture::start();
    let dora = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Dora Dean\r\nEND:VCARD\r\n";
    fixture.refusal.lose_create_answers(true);
    fixture.backend.create_contact(dora).unwrap_err();
    fixture.refusal.lose_create_answers(false);
    fixture.upload_and_refresh();
    let rows = fixture.backend.cached_contacts();
    let copy = rows.keys().next().expect("the refresh shows the contact");
    fixture.edit_offline(&Id::from(copy.as_str()), &format!("NOTE:{BAD}"));
    fixture
        .refusal
        .refuse("forbidden", "the word is not permitted");
    fixture.upload_and_refresh();

    let (added, _) = fixture.backend.create_contact(dora).unwrap();

    let shown = fixture.cached(copy);
    assert!(shown.contains(BAD), "{added} {copy}: {shown}");
}

/// Another client changed the card, so it has not the content of the lost try.
#[test]
fn a_new_contact_that_the_user_deletes_goes_away_with_the_edit_of_another_client() {
    let (fixture, dora) = new_contact_with_a_lost_answer();
    let id = fixture
        .client
        .contact_cards(&fixture.server.account_id())
        .unwrap()[0]
        .id
        .clone()
        .unwrap();
    change_on_the_server(&fixture, &id);

    assert_eq!(fixture.delete(&[dora]), Ok(()));
    fixture.upload_and_refresh();
    fixture.assert_dora_is_gone();
}

#[test]
fn a_deleted_contact_with_a_lost_answer_that_the_user_adds_again_stays() {
    let (fixture, dora) = new_contact_with_a_lost_answer();
    let uid_of = |card: String| serde_json::from_str::<Value>(&card).unwrap()["uid"].clone();
    let deleted = uid_of(fixture.only_dora());
    fixture.refusal.be_down(true);
    assert_eq!(fixture.delete(&[dora]), Ok(()));
    // The refresh that the deletion started fails.
    fixture.upload_and_refresh();

    fixture.create_offline_as(dora);
    fixture.refusal.be_down(false);
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    // A refresh can remove the deleted card at each moment, so the new one must be another.
    assert_ne!(uid_of(fixture.only_dora()), deleted);
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
}

/// No create reached the server, which has a different card with the `UID` of the import.
#[test]
fn the_deletion_of_a_refused_import_keeps_an_older_contact_with_its_uid() {
    let fixture = Fixture::start();
    let older = ContactCard::simple(fixture.book_id.clone(), "Dora Older", "old@example.com")
        .with_uid(LOCAL_UIDS[1]);
    fixture
        .client
        .contact_create(&fixture.server.account_id(), &older)
        .expect("the server made the card");
    let dora = fixture.create_offline_as(LOCAL_UIDS[1]);
    fixture.refusal.be_unavailable();
    fixture.upload_and_refresh();

    assert_eq!(fixture.delete(&[dora]), Ok(()));
    fixture.upload_and_refresh();

    assert!(fixture.server_has(&["Dora Older"]));
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
}

#[test]
fn a_refused_late_deletion_shows_the_contact_again_and_tells_the_user_one_time() {
    let (fixture, dora) = new_contact_with_a_lost_answer();
    // The first notice is about the lost answer.
    let earlier = fixture.notices().len();
    fixture.refusal.refuse("forbidden", "locked");
    fixture.refusal.0.lock().unwrap().deletes = true;

    assert_eq!(fixture.delete(&[dora]), Ok(()));
    fixture.upload_and_refresh();
    fixture.upload_and_refresh();

    assert_eq!(
        fixture.notices()[earlier..],
        ["The server did not delete the contact “Dora Dean”: locked"]
    );
    fixture.only_dora();
    assert_eq!(fixture.backend.cached_contacts().len(), 1);
}

#[test]
fn a_deleted_contact_does_not_show_again_while_the_server_cannot_remove_it() {
    let (fixture, dora) = new_contact_with_a_lost_answer();
    fixture.refusal.be_unavailable();
    fixture.refusal.0.lock().unwrap().deletes = true;

    assert_eq!(fixture.delete(&[dora]), Ok(()));
    fixture.upload_and_refresh();

    assert!(fixture.backend.cached_contacts().is_empty());
    fixture.only_dora();
    *fixture.refusal.0.lock().unwrap() = Refused::default();
    fixture.upload_and_refresh();
    fixture.assert_dora_is_gone();
}

/// The new server is a copy of the old one, so its card has the same `uid`.
#[test]
fn a_late_deletion_for_the_old_server_removes_no_contact_from_the_new_server() {
    let new = MockServer::builder().start();
    let mut uid = String::new();
    let (fixture, _) = with_changed_server_after(&new, |fixture, _| {
        let dora = fixture.create_offline_as(LOCAL_UIDS[0]);
        fixture.refusal.lose_create_answers(true);
        fixture.upload_and_refresh();
        let card: Value = serde_json::from_str(&fixture.only_dora()).unwrap();
        uid = card["uid"].as_str().unwrap().to_owned();
        fixture.refusal.be_down(true);
        assert_eq!(fixture.delete(&[dora]), Ok(()));
        fixture.upload_and_refresh();
    });
    let client = Client::connect(new.origin(), Credentials::none()).expect("client connect");
    let mut card = client.contact_cards(&new.account_id()).unwrap().remove(0);
    (card.id, card.uid) = (None, Some(uid));
    client.contact_create(&new.account_id(), &card).unwrap();
    let before = cards_of(&new);

    fixture.upload_and_refresh();
    // SAFETY: a live cache.
    let notes = unsafe { deleted_creates::all(fixture.backend.cache.cast()) };
    assert_eq!(notes, []);
    fixture.upload_and_refresh();

    assert_eq!(cards_of(&new), before);
}

#[test]
fn a_late_deletion_that_always_fails_does_not_stop_each_refresh() {
    type Fault = fn(&mut Refused);
    let faults: [(&str, usize, Fault); 4] = [
        ("unsupportedFilter", 1, |server| {
            server.search_error = Some("unsupportedFilter")
        }),
        ("invalidArguments", 1, |server| {
            server.search_error = Some("invalidArguments")
        }),
        ("500", 3, |server| server.search_status = Some(500)),
        ("serverFail", 3, |server| {
            server.error = Some(("serverFail", "internal error"));
            server.deletes = true;
        }),
    ];
    for (case, refreshes, fault) in faults {
        let (fixture, dora) = new_contact_with_a_lost_answer();
        fixture.refusal.be_down(true);
        assert_eq!(fixture.delete(&[dora]), Ok(()));
        fixture.upload_and_refresh();
        fixture.refusal.be_down(false);
        fault(&mut fixture.refusal.0.lock().unwrap());
        fixture.add_contact("Alice Adams");

        for refresh in 1..=refreshes + 1 {
            fixture.upload_and_refresh();
            let shown = fixture.backend.cached_contacts().len();
            let expected = if refresh < refreshes { 0 } else { 2 };
            assert_eq!(shown, expected, "{case}, refresh {refresh}");
        }

        let mut notices = fixture.notices();
        notices.retain(|notice| notice.starts_with("The server did not delete"));
        assert_eq!(notices.len(), 1, "{case}: {notices:?}");
    }
}

/// The server can come back, so these failures do not end the removal.
#[test]
fn a_late_deletion_waits_as_long_as_the_server_is_unavailable() {
    type Fault = fn(&mut Refused);
    let faults: [(&str, Fault); 3] = [
        ("503", |server| server.search_status = Some(503)),
        ("429", |server| server.search_status = Some(429)),
        ("serverUnavailable", |server| {
            server.search_error = Some("serverUnavailable")
        }),
    ];
    for (case, fault) in faults {
        let (fixture, dora) = new_contact_with_a_lost_answer();
        fault(&mut fixture.refusal.0.lock().unwrap());
        assert_eq!(fixture.delete(&[dora]), Ok(()));

        for _ in 0..5 {
            fixture.upload_and_refresh();
        }

        assert_eq!(fixture.backend.cached_contacts().len(), 0, "{case}");
        *fixture.refusal.0.lock().unwrap() = Refused::default();
        fixture.upload_and_refresh();
        assert_eq!(fixture.cards_on_the_server(), [""; 0], "{case}");
    }
}

/// The answer to the create of a new contact got lost, and a refresh shows it a second time.
/// The user deletes the server copy offline and keeps the new contact.
#[test]
fn a_new_contact_stays_when_the_user_deletes_its_server_copy() {
    for (edits_first, is_refused) in [(true, false), (false, false), (true, true), (false, true)] {
        let fixture = Fixture::start();
        let dora = fixture.import_with_a_lost_answer();
        fixture.backend.refresh();
        fixture.set_online(false);
        let rows = fixture.backend.cached_contacts();
        assert_eq!(rows.len(), 2, "{rows:?}");
        let copy = rows.keys().find(|row| *row != dora).unwrap();

        if edits_first {
            fixture.correct_offline(dora);
        }
        fixture.delete(&[copy]).unwrap();
        if !edits_first {
            fixture.correct_offline(dora);
        }
        if is_refused {
            // Stalwart refuses a second card with the same uid.
            fixture
                .refusal
                .refuse("invalidProperties", "the uid exists");
        }
        fixture.set_online(true);
        fixture.upload_and_refresh();
        fixture.refusal.0.lock().unwrap().error = None;
        fixture.upload_and_refresh();
        fixture.upload_and_refresh();

        assert!(
            fixture.only_dora().contains("corrected"),
            "{edits_first} {is_refused}"
        );
        assert_eq!(fixture.backend.cached_contacts().len(), 1);
    }
}

impl Fixture {
    /// Replaces the line `name` of the contact `id` offline.
    fn edit_line_offline(&self, id: &Id, name: &str, value: &str) {
        let vcard = self.backend.cached_contact_vcard(id.as_str());
        let vcard = vcard.replace("\r\n ", "");
        let old = vcard.lines().find(|line| line.starts_with(name)).unwrap();
        let extra = self.backend.cached_extra(id.as_str());
        let vcard = vcard.replace(old, &format!("{name}{value}"));
        self.save_offline(&vcard, extra.as_deref());
    }

    /// Uploads. The server obeys the update, but its answer does not arrive.
    fn lose_the_update(&self) {
        self.refusal.0.lock().unwrap().lose_update_answers = true;
        self.upload_and_refresh();
        self.refusal.0.lock().unwrap().lose_update_answers = false;
    }
}

/// The first edit then looks like a change of another client.
#[test]
fn a_second_offline_edit_after_a_lost_answer_reaches_the_server() {
    let gif = |size: &str| format!(";ENCODING=b;TYPE=GIF:R0lGODlh{size}AAAAADs=");
    let cases = [
        ("NOTE", [":Old", ":First", ":Second"].map(str::to_owned)),
        ("ORG", [":Old", ":First", ":Second"].map(str::to_owned)),
        ("TEL", [":+491", ":+492", ":+493"].map(str::to_owned)),
        ("FN", [":Alice Adams", ":Alice", ":Ally"].map(str::to_owned)),
        ("PHOTO", ["AQAB", "AgAC", "AwAD"].map(gif)),
    ];
    for (name, [old, first, second]) in &cases {
        for (last, remote) in [(second, None), (old, None), (second, Some("Remote"))] {
            if remote.is_some() && *name != "NOTE" {
                continue;
            }
            let fixture = Fixture::start();
            let alice = fixture.add_contact("Alice Adams");
            fixture.upload_and_refresh();
            if *name != "FN" {
                let vcard = fixture.with_line(alice.as_str(), &format!("{name}{old}"));
                fixture.backend.modify_contact(&vcard).unwrap();
            }
            fixture.edit_line_offline(&alice, name, first);
            fixture.lose_the_update();
            let mut patch = json!({"nicknames": {"n": {"name": "Al"}}});
            if let Some(remote) = remote {
                patch["notes/n1/note"] = json!(remote);
            }
            let account = fixture.server.account_id();
            fixture
                .client
                .contact_update(&account, &alice, patch)
                .unwrap();
            fixture.edit_line_offline(&alice, name, last);

            fixture.upload_and_refresh();

            let versions = fixture.backend.cached_extra(alice.as_str()).unwrap();
            let shown = edit_base::versions_of(&versions).swap_remove(0);
            let shown = shown.replace("\r\n ", "");
            let line = shown.lines().find(|line| line.starts_with(name)).unwrap();
            let expected = remote.unwrap_or(last.rsplit(':').next().unwrap());
            assert!(line.ends_with(expected), "{name}: {line}, not {expected}");
            assert!(
                shown.contains("NICKNAME") && shown.contains("Al"),
                "{shown}"
            );
            let state = fixture.offline_state(alice.as_str());
            assert_eq!(state, E_OFFLINE_STATE_SYNCED);
        }
    }
}

/// The server then has the entry under a key that the base does not have.
#[test]
fn a_second_offline_edit_of_an_added_entry_after_a_lost_answer_changes_that_entry() {
    for (name, own_key) in [("EMAIL", "emails"), ("TEL", "phones")] {
        for remote in [false, true] {
            let fixture = Fixture::start();
            let alice = fixture.add_contact("Alice Adams");
            fixture.upload_and_refresh();
            let extra = fixture.backend.cached_extra(alice.as_str());
            let vcard = fixture.with_line(alice.as_str(), &format!("{name}:first"));
            fixture.save_offline(&vcard, extra.as_deref());
            fixture.lose_the_update();
            if remote {
                let account = fixture.server.account_id();
                let patch =
                    json!({format!("{own_key}/other"): {"address": "remote", "number": "remote"}});
                fixture
                    .client
                    .contact_update(&account, &alice, patch)
                    .unwrap();
            }
            fixture.edit_line_offline(&alice, &format!("{name}:first"), "2");

            fixture.upload_and_refresh();

            let shown = fixture.backend.cached_contact_vcard(alice.as_str());
            let mut values: Vec<_> = shown
                .lines()
                .filter(|line| line.starts_with(name))
                .filter_map(|line| line.rsplit(':').next())
                .collect();
            values.sort_unstable();
            // The contact has this address from the start.
            values.retain(|value| *value != "a@example.com");
            let expected: &[&str] = if remote {
                &["first2", "remote"]
            } else {
                &["first2"]
            };
            assert_eq!(values, expected, "{shown}");
        }
    }
}

/// The base of the second edit names the members of the list as the first edit does.
#[test]
fn a_second_offline_edit_of_a_list_after_a_lost_answer_changes_its_members() {
    let edits = [
        ("Friends", &["Ann", "Ben"][..]),
        ("Pals", &["Ann", "Ben"]),
        ("Friends", &["Ann", "Ben", "Cid"]),
        ("Friends", &["Ann"]),
        ("Friends", &["Cid"]),
    ];
    let start = edits[0];
    for first in &edits[1..] {
        for second in edits.iter().filter(|edit| *edit != first) {
            let fixture = Fixture::start();
            let people = ["Ann", "Ben", "Cid"].map(|name| (name, fixture.add_contact(name)));
            let vcard = |uid: &str, (title, names): (&str, &[&str])| {
                let people = people.iter().filter(|(name, _)| names.contains(name));
                let members: Vec<_> = people
                    .map(|(_, id)| (id.as_str(), "a@example.com"))
                    .collect();
                list_vcard(uid, &members).replace("FN:Friends", &format!("FN:{title}"))
            };
            let created = fixture.backend.create_contact(&vcard("new", start));
            let (list, _) = created.expect("the server made the list");
            let edit_offline = |edit| {
                let extra = fixture.backend.cached_extra(&list);
                fixture.save_offline(&vcard(&list, edit), extra.as_deref());
            };
            edit_offline(*first);
            fixture.lose_the_update();

            edit_offline(*second);
            fixture.upload_and_refresh();

            let card = fixture.card_with(r#""kind":"group""#);
            let members = card["members"].as_object().unwrap();
            let is_member = |name: &str| {
                let person = fixture.card_with(&format!(r#""full":"{name}""#));
                members.contains_key(person["uid"].as_str().unwrap())
            };
            let context = format!("{first:?}, then {second:?}: {card}");
            assert_eq!(card["name"]["full"], second.0, "{context}");
            assert_eq!(members.len(), second.1.len(), "{context}");
            assert!(second.1.iter().all(|name| is_member(name)), "{context}");
        }
    }
}

#[test]
fn a_second_offline_name_of_a_list_after_a_lost_answer_keeps_a_member_of_another_client() {
    let fixture = Fixture::start();
    let ann = fixture.add_contact("Ann");
    fixture.add_contact("Cid");
    let members = [(ann.as_str(), "a@example.com")];
    let created = fixture.backend.create_contact(&list_vcard("new", &members));
    let (list, _) = created.expect("the server made the list");
    let name_offline = |name: &str| {
        let vcard = list_vcard(&list, &members).replace("FN:Friends", &format!("FN:{name}"));
        fixture.save_offline(&vcard, fixture.backend.cached_extra(&list).as_deref());
    };
    name_offline("Pals");
    fixture.lose_the_update();
    let cid = fixture.card_with(r#""full":"Cid""#);
    let member = format!("members/{}", cid["uid"].as_str().unwrap());
    let account = fixture.server.account_id();
    let patch = json!({member: true});
    let updated = fixture
        .client
        .contact_update(&account, &list.as_str().into(), patch);
    updated.expect("the server takes the member");

    name_offline("Mates");
    fixture.upload_and_refresh();

    let card = fixture.card_with(r#""kind":"group""#);
    assert_eq!(card["name"]["full"], "Mates", "{card}");
    assert_eq!(card["members"].as_object().unwrap().len(), 2, "{card}");
}

impl Fixture {
    /// Saves `vcard` as the contact editor does it, with the connection or without it.
    fn save_from_editor(&self, vcard: &str, online: bool) {
        self.set_online(online);
        let saved = self.backend.modify_contact(vcard);
        self.set_online(true);
        saved.map(drop).expect("the save succeeds");
    }

    /// `shown`, the text in an editor, with `value` in the line `name`.
    fn in_editor(shown: &str, name: &str, value: &str) -> String {
        let shown = shown.replace("\r\n ", "");
        let old = shown.lines().find(|line| line.starts_with(name)).unwrap();
        shown.replace(old, &format!("{name}{value}"))
    }
}

/// The editor shows the text of an offline edit, and stays open during the upload.
#[test]
fn an_editor_open_during_the_upload_can_set_a_field_back() {
    let gif = |size: &str| format!(";ENCODING=b;TYPE=GIF:R0lGODlh{size}AAAAADs=");
    let cases = [
        ("NOTE", [":Old", ":First", ":Third"].map(str::to_owned)),
        ("ORG", [":Old", ":First", ":Third"].map(str::to_owned)),
        ("FN", [":Alice Adams", ":Alice", ":Ally"].map(str::to_owned)),
        ("TEL", [":+491", ":+492", ":+493"].map(str::to_owned)),
        (
            "EMAIL",
            [":a@example.com", ":b@example.com", ":c@example.com"].map(str::to_owned),
        ),
        ("PHOTO", ["AQAB", "AgAC", "AwAD"].map(gif)),
    ];
    for (name, [old, first, third]) in &cases {
        for (last, online) in [(old, true), (third, true), (old, false), (third, false)] {
            let fixture = Fixture::start();
            let alice = fixture.add_contact("Alice Adams");
            fixture.upload_and_refresh();
            let cached = || fixture.backend.cached_contact_vcard(alice.as_str());
            if !["FN", "EMAIL"].contains(name) {
                let vcard = fixture.with_line(alice.as_str(), &format!("{name}{old}"));
                fixture.backend.modify_contact(&vcard).unwrap();
            }
            fixture.save_from_editor(&Fixture::in_editor(&cached(), name, first), false);
            let open = cached();
            fixture.upload_and_refresh();
            let account = fixture.server.account_id();
            let patch = json!({"nicknames": {"n": {"name": "Al"}}});
            let updated = fixture.client.contact_update(&account, &alice, patch);
            updated.expect("the server takes the change");
            fixture.upload_and_refresh();

            fixture.save_from_editor(&Fixture::in_editor(&open, name, last), online);
            fixture.upload_and_refresh();

            let extra = fixture.backend.cached_extra(alice.as_str()).unwrap();
            let shown = edit_base::versions_of(&extra).swap_remove(0);
            let shown = shown.replace("\r\n ", "");
            let context = format!("{name}{last}, online: {online}: {shown}");
            let line = shown.lines().find(|line| line.starts_with(name));
            let value = last.rsplit(':').next().unwrap();
            assert!(line.is_some_and(|line| line.ends_with(value)), "{context}");
            assert!(shown.contains("Al\r\n"), "{context}");
            assert!(!shown.contains("X-JMAP-BASE"), "{context}");
            let state = fixture.offline_state(alice.as_str());
            assert_eq!(state, E_OFFLINE_STATE_SYNCED, "{context}");
        }
    }
}

#[test]
fn an_editor_of_a_list_open_during_the_upload_can_set_its_members_back() {
    let edits = [
        ("Pals", &["Ann", "Ben"][..]),
        ("Friends", &["Ann", "Ben", "Cid"]),
        ("Friends", &["Ann"]),
    ];
    for (title, names) in edits {
        for online in [true, false] {
            let fixture = Fixture::start();
            let people = ["Ann", "Ben", "Cid"].map(|name| (name, fixture.add_contact(name)));
            let vcard = |uid: &str, title: &str, names: &[&str]| {
                let people = people.iter().filter(|(name, _)| names.contains(name));
                let members: Vec<_> = people
                    .map(|(_, id)| (id.as_str(), "a@example.com"))
                    .collect();
                list_vcard(uid, &members).replace("FN:Friends", &format!("FN:{title}"))
            };
            let stamped = |shown: &str, vcard: &str| {
                let (_, stamp) = edit_base::unstamp(shown);
                edit_base::stamp(vcard, "VCARD", &stamp.unwrap())
            };
            let created = fixture
                .backend
                .create_contact(&vcard("new", "Friends", &["Ann", "Ben"]));
            let (list, _) = created.expect("the server made the list");
            fixture.upload_and_refresh();
            let cached = || fixture.backend.cached_contact_vcard(&list);
            let edited = stamped(&cached(), &vcard(&list, title, names));
            fixture.save_from_editor(&edited, false);
            let open = cached();
            fixture.upload_and_refresh();

            let back = stamped(&open, &vcard(&list, "Friends", &["Ann", "Ben"]));
            fixture.save_from_editor(&back, online);
            fixture.upload_and_refresh();

            let card = fixture.card_with(r#""kind":"group""#);
            let context = format!("{title} {names:?}, online: {online}: {card}");
            assert_eq!(card["name"]["full"], "Friends", "{context}");
            let members = card["members"].as_object().unwrap();
            assert_eq!(members.len(), 2, "{context}");
            for name in ["Ann", "Ben"] {
                let person = fixture.card_with(&format!(r#""full":"{name}""#));
                let uid = person["uid"].as_str().unwrap();
                assert!(members.contains_key(uid), "{context}");
            }
        }
    }
}

/// The note of another client wins at the upload, and the editor does not show it.
#[test]
fn an_editor_open_during_the_upload_does_not_undo_the_change_of_another_client() {
    for online in [true, false] {
        let fixture = Fixture::start();
        let alice = fixture.add_contact("Alice Adams");
        fixture.upload_and_refresh();
        let cached = || fixture.backend.cached_contact_vcard(alice.as_str());
        let vcard = fixture.with_line(alice.as_str(), "NOTE:Old\r\nORG:Shop");
        fixture.backend.modify_contact(&vcard).unwrap();
        fixture.save_from_editor(&Fixture::in_editor(&cached(), "NOTE", ":First"), false);
        let open = cached();
        let account = fixture.server.account_id();
        let patch = json!({"notes/n1/note": "Remote"});
        let updated = fixture.client.contact_update(&account, &alice, patch);
        updated.expect("the server takes the change");
        fixture.upload_and_refresh();

        fixture.save_from_editor(&Fixture::in_editor(&open, "ORG", ":Bank"), online);
        fixture.upload_and_refresh();

        let card = fixture.card_with("Alice Adams");
        assert_eq!(card["notes"]["n1"]["note"], "Remote", "{card}");
        assert!(card["organizations"].to_string().contains("Bank"), "{card}");
    }
}

/// The user saves two more times offline. Evolution reads the contact again after each save.
#[test]
fn an_editor_open_during_the_upload_can_change_a_field_two_times_offline() {
    for steps in [[":Third", ":Old"], [":Old", ":First"]] {
        let fixture = Fixture::start();
        let alice = fixture.add_contact("Alice Adams");
        fixture.upload_and_refresh();
        let cached = || fixture.backend.cached_contact_vcard(alice.as_str());
        let vcard = fixture.with_line(alice.as_str(), "NOTE:Old");
        fixture.backend.modify_contact(&vcard).unwrap();
        fixture.save_from_editor(&Fixture::in_editor(&cached(), "NOTE", ":First"), false);
        let mut open = cached();
        fixture.upload_and_refresh();

        for step in steps {
            fixture.save_from_editor(&Fixture::in_editor(&open, "NOTE", step), false);
            open = cached();
        }
        fixture.upload_and_refresh();

        let card = fixture.card_with("Alice Adams");
        let expected = steps[1].trim_start_matches(':');
        assert_eq!(card["notes"]["n1"]["note"], expected, "{card}");
        let sent = card.to_string();
        assert!(!sent.contains("jmap-base") && !sent.contains("JMAP-BASE"));
    }
}

/// The cache keeps 4 versions of a contact as the base of an edit.
#[test]
fn an_editor_from_before_the_kept_versions_keeps_an_earlier_offline_change() {
    let fixture = Fixture::start();
    let alice = fixture.add_contact("Alice Adams");
    fixture.upload_and_refresh();
    let cached = || fixture.backend.cached_contact_vcard(alice.as_str());
    let open = cached();
    let account = fixture.server.account_id();
    for name in ["A", "B", "C", "D", "Al"] {
        let patch = json!({"nicknames": {"n": {"name": name}}});
        let updated = fixture.client.contact_update(&account, &alice, patch);
        updated.expect("the server takes the change");
        fixture.upload_and_refresh();
    }

    fixture.set_online(false);
    let mine = fixture.with_line(alice.as_str(), "NOTE:Mine");
    let first = fixture.backend.modify_contact(&mine);
    first.map(drop).expect("the save succeeds");
    let edited = open.replace("END:VCARD", "ORG:Old\r\nEND:VCARD");
    let saved = fixture.backend.modify_contact(&edited);
    fixture.set_online(true);
    fixture.upload_and_refresh();

    let extra = fixture.backend.cached_extra(alice.as_str()).unwrap();
    let shown = edit_base::versions_of(&extra).swap_remove(0);
    assert!(shown.contains(":Mine\r\n"), "{shown}");
    assert!(shown.contains(":Al\r\n"), "{shown}");
    assert!(saved.is_err(), "{shown}");
    assert_eq!(fixture.notices(), Vec::<String>::new());
}
