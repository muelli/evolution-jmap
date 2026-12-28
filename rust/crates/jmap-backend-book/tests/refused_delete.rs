// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The upload of a contact deletion that the user made offline and that the server refuses.
//!
//! EDS stops the upload at an error that it does not know, and then asks for no
//! changes. One refused deletion must not stop the address book.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use common::live::LiveBookBackend;
use eds_sys::{
    E_CACHE_IS_OFFLINE, E_OFFLINE_STATE_LOCALLY_DELETED, E_OFFLINE_STATE_SYNCED,
    E_OFFLINE_STATE_UNKNOWN, EBookBackend, EBookBackendSync, EOfflineState,
    e_book_backend_schedule_custom_operation, e_book_backend_sync_remove_contacts,
    e_book_cache_remove_contact, e_book_meta_backend_schedule_refresh, e_cache_get_offline_state,
};
use gio_sys::GCancellable;
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_idle_add, g_slist_free_full, gboolean,
    gchar, gpointer,
};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_backend_core::object_data::ObjectData;
use jmap_book_sync::BookSync;
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use serde_json::{Value, json};

/// The error notices of one backend, stored on the backend GObject so a freed
/// address reused by a later test never carries an older test's notices.
static NOTICES: ObjectData<Arc<Mutex<Vec<String>>>> = ObjectData::new(c"test-error-notices");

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
    // SAFETY: `backend` is a live `EBookBackend` GObject; `NOTICES` is set once
    // in `Fixture::start` and freed only when GObject finalizes `backend`.
    if let Some(notices) = unsafe { NOTICES.get(backend.cast()) } {
        notices.lock().unwrap().push(message);
    }
}

/// The answer of the server to a destroy of one contact.
#[derive(Clone, Default)]
struct Refusal(Arc<Mutex<Refused>>);

#[derive(Default)]
struct Refused {
    /// The contact, and the type of the `SetError`.
    card: Option<(String, &'static str)>,
    /// Whether each `ContactCard/get` after the refusal fails, until `allow_reads`.
    then_fail_reads: bool,
    reads_fail: bool,
}

impl Refusal {
    fn refuse(&self, id: &Id, error_type: &'static str) {
        self.0.lock().unwrap().card = Some((id.to_string(), error_type));
    }

    fn then_fail_reads(&self) {
        self.0.lock().unwrap().then_fail_reads = true;
    }

    fn answer(&self, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        let request: Value = serde_json::from_slice(body).ok()?;
        let call = &request["methodCalls"][0];
        let mut refused = self.0.lock().unwrap();
        if refused.reads_fail && call[0] == "ContactCard/get" {
            refused.reads_fail = false;
            return Some((500, Vec::new()));
        }
        let (id, error_type) = refused.card.clone()?;
        let destroys = call[1]["destroy"].as_array()?;
        if call[0] != "ContactCard/set" || !destroys.contains(&json!(id)) {
            return None;
        }
        refused.reads_fail = refused.then_fail_reads;
        let error = json!({ "type": error_type, "description": "the card is \u{202e}locked" });
        let answer = json!({
            "methodResponses": [["ContactCard/set", {
                "accountId": call[1]["accountId"],
                "newState": "1",
                "notDestroyed": { id: error },
            }, call[2]]],
            "sessionState": "1",
        });
        Some((200, serde_json::to_vec(&answer).ok()?))
    }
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
        self.inner.execute(request)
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

unsafe extern "C" fn send_done(user_data: gpointer) -> gboolean {
    // SAFETY: `user_data` is the boxed sender that `upload_and_refresh` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
    GFALSE
}

unsafe extern "C" fn tell_the_test(
    _backend: *mut EBookBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // Wait for one turn of the default main loop: EDS dispatches this next
    // operation before its completion callback calls `notify_error` for the
    // failed refresh that ran ahead of it.
    // SAFETY: `user_data` moves to `send_done`, which frees it once.
    unsafe { g_idle_add(Some(send_done), user_data) };
}

struct Fixture {
    server: MockServer,
    client: Client,
    book_id: Id,
    backend: LiveBookBackend,
    refusal: Refusal,
    notices: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn start() -> Self {
        run_main_loop();
        let server = MockServer::builder().start();
        let book_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_address_book("Personal", true)
        });
        let backend = LiveBookBackend::new(&server, &book_id);
        let notices = Arc::new(Mutex::new(Vec::new()));
        // SAFETY: `backend.raw` is a live GObject; `NOTICES` is set once before
        // any refusal is configured and dropped when GObject finalizes `backend.raw`.
        unsafe { NOTICES.set(backend.raw.cast(), Arc::clone(&notices)) };
        let refusal = Refusal::default();
        let client = Client::builder()
            .transport(RefusingTransport {
                inner: UreqTransport::default(),
                refusal: refusal.clone(),
            })
            .connect(server.origin(), Credentials::none())
            .expect("client connect");
        let sync = BookSync::new(client, server.account_id(), book_id.clone());
        // SAFETY: a live instance of `JmapBookBackend`.
        unsafe { (*backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
        let fixture = Self {
            client: Client::connect(server.origin(), Credentials::none()).expect("client connect"),
            server,
            book_id,
            backend,
            refusal,
            notices,
        };
        // Drain the initial refresh started by `e_backend_set_online` in
        // `LiveBookBackend::new` so it cannot coalesce with the test's first refresh.
        fixture.upload_and_refresh();
        fixture
    }

    fn add_contact(&self, name: &str) -> Id {
        let card = ContactCard::simple(self.book_id.clone(), name, "a@example.com");
        self.client
            .contact_create(&self.server.account_id(), &card)
            .expect("the server made the card")
            .id
            .expect("the server gave an id")
    }

    fn is_on_the_server(&self, id: &Id) -> bool {
        let answer = self
            .client
            .contact_get(&self.server.account_id(), std::slice::from_ref(id))
            .expect("the server answers");
        !answer.list.is_empty()
    }

    /// Deletes a contact as EDS does it for the user with no connection.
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
        assert_eq!(self.offline_state(id), E_OFFLINE_STATE_LOCALLY_DELETED);
    }

    fn offline_state(&self, id: &Id) -> EOfflineState {
        let uid = CString::new(id.as_str()).unwrap();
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
        self.notices.lock().unwrap().clone()
    }
}

/// Deletes Alice and Bob offline and adds Carol on the server. The server refuses the destroy of Alice.
fn refused_with_other_changes(error_type: &'static str) -> (Fixture, [Id; 3]) {
    let fixture = Fixture::start();
    let alice = fixture.add_contact("Alice Adams");
    let bob = fixture.add_contact("Bob Brown");
    fixture.upload_and_refresh();
    fixture.delete_offline(&alice);
    fixture.delete_offline(&bob);
    let carol = fixture.add_contact("Carol Clark");
    fixture.refusal.refuse(&alice, error_type);
    (fixture, [alice, bob, carol])
}

fn assert_alice_is_back(fixture: &Fixture, [alice, bob, carol]: &[Id; 3]) {
    let vcard = fixture.backend.try_cached_contact_vcard(alice.as_str());
    assert!(
        vcard.is_some_and(|vcard| vcard.contains("Alice Adams")),
        "the refused contact did not come back"
    );
    assert_eq!(fixture.offline_state(alice), E_OFFLINE_STATE_SYNCED);
    assert!(!fixture.is_on_the_server(bob), "Bob was not uploaded");
    assert_eq!(fixture.offline_state(bob), E_OFFLINE_STATE_UNKNOWN);
    assert!(
        fixture
            .backend
            .try_cached_contact_vcard(carol.as_str())
            .is_some(),
        "the refresh did not bring Carol"
    );
    assert_eq!(
        fixture.notices(),
        ["The server did not delete the contact “Alice Adams”: the card is locked"]
    );
}

#[test]
fn a_refused_offline_delete_brings_the_contact_back_and_does_not_stop_the_other_changes() {
    let (fixture, ids) = refused_with_other_changes("forbidden");

    fixture.upload_and_refresh();
    assert_alice_is_back(&fixture, &ids);

    // The deletion does not wait any more: the user gets no second notice.
    fixture.upload_and_refresh();
    assert_alice_is_back(&fixture, &ids);
}

#[test]
fn a_refused_offline_delete_with_a_failed_read_after_it_brings_the_contact_back() {
    let (fixture, ids) = refused_with_other_changes("forbidden");
    fixture.refusal.then_fail_reads();

    fixture.upload_and_refresh();

    assert_alice_is_back(&fixture, &ids);
}

#[test]
fn an_offline_delete_that_the_server_can_take_later_stays_pending() {
    let (fixture, [alice, ..]) = refused_with_other_changes("rateLimit");

    fixture.upload_and_refresh();

    assert_eq!(
        fixture.offline_state(&alice),
        E_OFFLINE_STATE_LOCALLY_DELETED
    );
    // EDS itself reports the refresh that failed.
    assert_eq!(
        fixture.notices(),
        ["set error: rateLimit (the card is locked)"]
    );
}

#[test]
fn a_refused_online_delete_gives_the_error_to_the_client() {
    let fixture = Fixture::start();
    let alice = fixture.add_contact("Alice Adams");
    fixture.upload_and_refresh();
    fixture.refusal.refuse(&alice, "forbidden");

    let uid = CString::new(alice.as_str()).unwrap();
    let uids = [uid.as_ptr(), ptr::null()];
    let mut removed: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live backend, a NULL-terminated array and writable out-parameters.
    let ok: gboolean = unsafe {
        e_book_backend_sync_remove_contacts(
            fixture.backend.raw.cast::<EBookBackendSync>(),
            uids.as_ptr().cast(),
            0,
            &mut removed,
            ptr::null_mut(),
            &mut error,
        )
    };

    assert_eq!(ok, GFALSE, "the client was not told of the refusal");
    assert!(!error.is_null());
    // SAFETY: the error and the list of strings that the call gave.
    unsafe {
        g_error_free(error);
        g_slist_free_full(removed, Some(g_free));
    }
    assert_eq!(fixture.offline_state(&alice), E_OFFLINE_STATE_SYNCED);
    assert_eq!(fixture.notices(), [""; 0]);
}

/// The notice after the server refused the offline deletion of a contact with this name.
fn notice_for_the_name(name: &str) -> (Id, Vec<String>) {
    let fixture = Fixture::start();
    let contact = fixture.add_contact(name);
    fixture.upload_and_refresh();
    fixture.delete_offline(&contact);
    fixture.refusal.refuse(&contact, "forbidden");
    fixture.upload_and_refresh();
    (contact, fixture.notices())
}

#[test]
fn a_contact_name_cannot_turn_the_text_of_the_notice_around() {
    let (_, notices) = notice_for_the_name("Alice \u{202e}Adams");
    assert_eq!(
        notices,
        ["The server did not delete the contact “Alice Adams”: the card is locked"]
    );
}

#[test]
fn the_notice_names_a_contact_with_an_invisible_name_by_its_id() {
    let (id, notices) = notice_for_the_name("\u{200b}");
    assert_eq!(
        notices,
        [format!(
            "The server did not delete the contact “{id}”: the card is locked"
        )]
    );
}
