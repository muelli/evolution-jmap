// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic network fault tests for the JMAP address book backend.
//!
//! Covers contact create, change, delete, multi-book membership and moves,
//! contact lists, and push-during-refresh under lost requests, lost responses,
//! duplicate requests, proxy/rate-limit/truncated responses, and reordered
//! push/refresh interleavings.

mod common;

use std::collections::BTreeMap;
use std::ffi::CString;
use std::ptr;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use common::live::LiveBookBackend;
use eds_sys::{
    E_CACHE_IS_OFFLINE, E_OFFLINE_STATE_LOCALLY_CREATED, E_OFFLINE_STATE_LOCALLY_DELETED,
    E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED, EBookBackend, EOfflineState,
    e_book_backend_schedule_custom_operation, e_book_cache_put_contact,
    e_book_cache_remove_contact, e_book_meta_backend_schedule_refresh, e_cache_get_offline_state,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, g_idle_add, gboolean, gpointer};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_backend_book::marshal;
use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use jmap_test_support::{Fault, FaultHandle, FaultTransport, GATE_TIMEOUT};
use serde_json::json;

fn run_main_loop() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            loop {
                // SAFETY: NULL is the default main context.
                unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GTRUE) };
            }
        });
    });
}

unsafe extern "C" fn send_done(user_data: gpointer) -> gboolean {
    // SAFETY: `user_data` is the boxed sender moved from `tell_the_test`.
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
    // SAFETY: `user_data` moves into `send_done`, which frees it once.
    unsafe { g_idle_add(Some(send_done), user_data) };
}

struct Fixture {
    server: MockServer,
    other: Client,
    book_id: Id,
    backend: LiveBookBackend,
    faults: FaultHandle,
}

impl Fixture {
    fn start() -> Self {
        run_main_loop();
        let server = MockServer::builder().without_event_source().start();
        let book_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_address_book("Personal", true)
        });
        let backend = LiveBookBackend::new(&server, &book_id);
        let transport = FaultTransport::new();
        let faults = transport.handle();
        let client = Client::builder()
            .transport(transport)
            .max_rate_limit_retries(3)
            .max_retry_after(Duration::from_millis(5))
            .connect(server.origin(), Credentials::none())
            .expect("client connect");
        let sync = BookSync::new(client, server.account_id(), book_id.clone());
        // SAFETY: live `JmapBookBackend`.
        unsafe { (*backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
        let fixture = Self {
            other: Client::connect(server.origin(), Credentials::none()).expect("other client"),
            server,
            book_id,
            backend,
            faults,
        };
        fixture.upload_and_refresh();
        fixture
    }

    fn add_contact(&self, name: &str, email: &str) -> Id {
        let card = ContactCard::simple(self.book_id.clone(), name, email);
        self.other
            .contact_create(&self.server.account_id(), &card)
            .expect("seed card")
            .id
            .expect("card id")
    }

    fn server_cards(&self) -> Vec<ContactCard> {
        self.other
            .contact_cards(&self.server.account_id())
            .expect("list cards")
    }

    fn save_offline(&self, vcard: &str, extra: Option<&str>) {
        let contact = marshal::contact_from_vcard(vcard);
        assert!(!contact.is_null(), "invalid vCard: {vcard}");
        let extra = extra.map(|e| CString::new(e).unwrap());
        // SAFETY: live cache and owned contact.
        let ok = unsafe {
            let ok = e_book_cache_put_contact(
                self.backend.cache,
                contact,
                extra.as_ref().map_or(ptr::null(), |e| e.as_ptr()),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            marshal::contact_unref(contact);
            ok
        };
        assert_eq!(ok, GTRUE);
    }

    fn delete_offline(&self, uid: &str) {
        let uid = CString::new(uid).unwrap();
        // SAFETY: live cache and valid C string.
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
    }

    fn offline_state(&self, uid: &str) -> EOfflineState {
        let uid = CString::new(uid).unwrap();
        // SAFETY: live cache and valid C string.
        unsafe {
            e_cache_get_offline_state(
                self.backend.cache.cast(),
                uid.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        }
    }

    fn upload_and_refresh(&self) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        // SAFETY: live backend; sentinel frees the boxed sender once.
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
            .recv_timeout(GATE_TIMEOUT)
            .expect("upload and refresh finished");
    }
}

#[test]
fn contact_create_lost_request_lands_once_on_next_refresh() {
    let f = Fixture::start();
    let vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-create-f1\r\nFN:Ada Lovelace\r\nEMAIL:ada@example.com\r\nEND:VCARD\r\n";
    f.save_offline(vcard, None);
    assert_eq!(
        f.offline_state("pas-id-create-f1"),
        E_OFFLINE_STATE_LOCALLY_CREATED
    );

    f.faults.on_next("ContactCard/set", Fault::DropRequest);
    f.upload_and_refresh();
    assert_eq!(f.server_cards().len(), 0);
    assert_eq!(
        f.offline_state("pas-id-create-f1"),
        E_OFFLINE_STATE_LOCALLY_CREATED
    );

    f.upload_and_refresh();
    assert_eq!(f.server_cards().len(), 1);
    assert_eq!(f.backend.cached_contacts().len(), 1);
}

#[test]
fn contact_create_proxy_error_and_rate_limit_keep_queued_and_land_once() {
    let f = Fixture::start();
    let vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-create-f6\r\nFN:Grace Hopper\r\nEMAIL:grace@example.com\r\nEND:VCARD\r\n";
    f.save_offline(vcard, None);

    f.faults.on_next(
        "ContactCard/set",
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert_eq!(f.server_cards().len(), 0);
    assert_eq!(
        f.offline_state("pas-id-create-f6"),
        E_OFFLINE_STATE_LOCALLY_CREATED
    );

    f.faults.on_next(
        "ContactCard/set",
        Fault::RateLimit {
            retry_after: Some(Duration::from_millis(1)),
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert_eq!(f.server_cards().len(), 0);
    assert_eq!(
        f.offline_state("pas-id-create-f6"),
        E_OFFLINE_STATE_LOCALLY_CREATED
    );

    f.upload_and_refresh();
    assert_eq!(f.server_cards().len(), 1);
    assert_eq!(f.backend.cached_contacts().len(), 1);
}

#[test]
fn contact_change_recovers_across_lost_request_lost_response_duplicate_and_proxy_faults() {
    let f = Fixture::start();
    let id = f.add_contact("Alice Adams", "alice@example.com");
    f.upload_and_refresh();

    // Lost request on offline edit.
    let v1 = f.backend.cached_contact_vcard(id.as_str());
    let extra1 = f.backend.cached_extra(id.as_str());
    let v2 = v1.replace("END:VCARD", "NOTE:edited-f1\r\nEND:VCARD");
    f.save_offline(&v2, extra1.as_deref());
    f.faults.on_next("ContactCard/set", Fault::DropRequest);
    f.upload_and_refresh();
    assert_eq!(
        f.offline_state(id.as_str()),
        E_OFFLINE_STATE_LOCALLY_MODIFIED
    );
    f.upload_and_refresh();
    assert_eq!(f.offline_state(id.as_str()), E_OFFLINE_STATE_SYNCED);
    assert!(
        f.backend
            .cached_contact_vcard(id.as_str())
            .contains("edited-f1")
    );

    // Lost response on offline edit: server applies v3, answer lost; next
    // refresh sees an empty patch and sends no second ContactCard/set.
    let v2_cached = f.backend.cached_contact_vcard(id.as_str());
    let extra2 = f.backend.cached_extra(id.as_str());
    let v3 = v2_cached.replace("edited-f1", "edited-f2");
    f.save_offline(&v3, extra2.as_deref());
    let sets_before = f.faults.calls_seen("ContactCard/set");
    f.faults.on_next("ContactCard/set", Fault::DropResponse);
    f.upload_and_refresh();
    assert_eq!(f.faults.calls_seen("ContactCard/set"), sets_before + 1);
    f.upload_and_refresh();
    assert_eq!(f.offline_state(id.as_str()), E_OFFLINE_STATE_SYNCED);
    assert_eq!(
        f.faults.calls_seen("ContactCard/set"),
        sets_before + 1,
        "retry after lost response on contact update must send no second /set"
    );
    assert!(
        f.backend
            .cached_contact_vcard(id.as_str())
            .contains("edited-f2")
    );

    // Duplicate request on online edit: Call 1 updates, Call 2 hits
    // stateMismatch, write_update refetches and succeeds with empty patch.
    let v3_cached = f.backend.cached_contact_vcard(id.as_str());
    let v4 = v3_cached.replace("edited-f2", "edited-f3");
    f.faults.on_next("ContactCard/set", Fault::DuplicateRequest);
    f.backend
        .modify_contact(&v4)
        .expect("duplicate update recovers via stateMismatch");
    f.upload_and_refresh();
    assert!(
        f.backend
            .cached_contact_vcard(id.as_str())
            .contains("edited-f3")
    );

    // 429 on ContactCard/get retries automatically; 502 and truncated response
    // on ContactCard/set recover cleanly on the next refresh.
    let v4_cached = f.backend.cached_contact_vcard(id.as_str());
    let extra4 = f.backend.cached_extra(id.as_str());
    let v5 = v4_cached.replace("edited-f3", "edited-f6");
    f.save_offline(&v5, extra4.as_deref());
    f.faults.on_next(
        "ContactCard/get",
        Fault::RateLimit {
            retry_after: Some(Duration::from_millis(1)),
            forward_first: false,
        },
    );
    f.faults.on_next(
        "ContactCard/set",
        Fault::ProxyHtmlError {
            status: 502,
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert_eq!(
        f.offline_state(id.as_str()),
        E_OFFLINE_STATE_LOCALLY_MODIFIED
    );
    f.faults.on_next(
        "ContactCard/set",
        Fault::TruncateResponse { keep_bytes: None },
    );
    f.upload_and_refresh();
    f.upload_and_refresh();
    assert_eq!(f.offline_state(id.as_str()), E_OFFLINE_STATE_SYNCED);
    assert!(
        f.backend
            .cached_contact_vcard(id.as_str())
            .contains("edited-f6")
    );
}

#[test]
fn contact_delete_converges_across_lost_request_lost_response_duplicate_and_proxy_faults() {
    let f = Fixture::start();
    let id1 = f.add_contact("Del One", "d1@example.com");
    let id2 = f.add_contact("Del Two", "d2@example.com");
    let id3 = f.add_contact("Del Three", "d3@example.com");
    f.upload_and_refresh();

    // Lost request then 503 on offline delete of id1.
    f.delete_offline(id1.as_str());
    f.faults.on_next("ContactCard/set", Fault::DropRequest);
    f.upload_and_refresh();
    assert_eq!(
        f.offline_state(id1.as_str()),
        E_OFFLINE_STATE_LOCALLY_DELETED
    );
    f.faults.on_next(
        "ContactCard/set",
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert_eq!(
        f.offline_state(id1.as_str()),
        E_OFFLINE_STATE_LOCALLY_DELETED
    );
    f.upload_and_refresh();
    assert!(f.backend.try_cached_contact_vcard(id1.as_str()).is_none());

    // Lost response on offline delete of id2: server destroys id2, retry
    // accepts notFound as success.
    f.delete_offline(id2.as_str());
    f.faults.on_next("ContactCard/set", Fault::DropResponse);
    f.upload_and_refresh();
    assert!(!f.server_cards().iter().any(|c| c.id.as_ref() == Some(&id2)));
    f.upload_and_refresh();
    assert!(f.backend.try_cached_contact_vcard(id2.as_str()).is_none());

    // Duplicate request on offline delete of id3: Call 1 destroys, Call 2 hits
    // stateMismatch, retry accepts notFound.
    f.delete_offline(id3.as_str());
    f.faults.on_next("ContactCard/set", Fault::DuplicateRequest);
    f.upload_and_refresh();
    assert!(f.backend.try_cached_contact_vcard(id3.as_str()).is_none());
    assert!(f.server_cards().is_empty());
}

#[test]
fn contact_server_move_between_books_recovers_after_changes_and_get_faults() {
    let f = Fixture::start();
    let other_book = f.server.with_account_mut(f.server.account_id(), |account| {
        account.seed_address_book("Work", true)
    });
    let id = f.add_contact("Mover", "mover@example.com");
    f.upload_and_refresh();
    assert!(f.backend.try_cached_contact_vcard(id.as_str()).is_some());

    f.other
        .contact_update(
            &f.server.account_id(),
            &id,
            json!({"addressBookIds": { other_book.as_str(): true }}),
        )
        .expect("move contact");

    f.faults.on_next("ContactCard/changes", Fault::DropRequest);
    f.upload_and_refresh();
    assert!(f.backend.try_cached_contact_vcard(id.as_str()).is_some());

    f.faults.on_next(
        "ContactCard/get",
        Fault::ProxyHtmlError {
            status: 504,
            forward_first: false,
        },
    );
    f.upload_and_refresh();
    assert!(f.backend.try_cached_contact_vcard(id.as_str()).is_some());

    f.upload_and_refresh();
    assert!(f.backend.try_cached_contact_vcard(id.as_str()).is_none());
    assert_eq!(f.server_cards().len(), 1);
}

#[test]
fn contact_multi_book_delete_lost_response_keeps_other_book() {
    let f = Fixture::start();
    let other_book = f.server.with_account_mut(f.server.account_id(), |account| {
        account.seed_address_book("Work", true)
    });
    let mut card = ContactCard::simple(f.book_id.clone(), "Shared Person", "shared@example.com");
    card.address_book_ids = Some(BTreeMap::from([
        (f.book_id.clone(), true),
        (other_book.clone(), true),
    ]));
    let id = f
        .other
        .contact_create(&f.server.account_id(), &card)
        .expect("create shared card")
        .id
        .expect("card id");
    f.upload_and_refresh();

    f.delete_offline(id.as_str());
    f.faults.on_next("ContactCard/set", Fault::DropResponse);
    f.upload_and_refresh();
    f.upload_and_refresh();

    let cards = f.server_cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0].address_book_ids.as_ref(),
        Some(&BTreeMap::from([(other_book, true)]))
    );
    assert!(f.backend.try_cached_contact_vcard(id.as_str()).is_none());
}

#[test]
fn contact_list_refresh_and_base_edit_recover_across_network_faults() {
    let f = Fixture::start();
    let m1 = f.add_contact("Member One", "m1@example.com");
    let m2 = f.add_contact("Member Two", "m2@example.com");
    let uid1 = f
        .other
        .contact_get(&f.server.account_id(), std::slice::from_ref(&m1))
        .unwrap()
        .list[0]
        .uid
        .clone()
        .unwrap();
    let uid2 = f
        .other
        .contact_get(&f.server.account_id(), std::slice::from_ref(&m2))
        .unwrap()
        .list[0]
        .uid
        .clone()
        .unwrap();

    let mut group = ContactCard::simple(f.book_id.clone(), "Team", "team@example.com");
    group.kind = Some("group".to_owned());
    group.members = Some(BTreeMap::from([(uid1.clone(), true), (uid2.clone(), true)]));
    let group_id = f
        .other
        .contact_create(&f.server.account_id(), &group)
        .unwrap()
        .id
        .unwrap();

    // A lost member lookup query during refresh fails the refresh instead of
    // caching the list with dropped members.
    f.faults.on_next("ContactCard/query", Fault::DropRequest);
    f.upload_and_refresh();
    assert!(
        f.backend
            .try_cached_contact_vcard(group_id.as_str())
            .is_none()
    );

    f.upload_and_refresh();
    let cached = f.backend.cached_contact_vcard(group_id.as_str());
    assert!(cached.contains(m1.as_str()));
    assert!(cached.contains(m2.as_str()));

    // Edit the list with a cached base (removing Member Two) under lost
    // response and retry: Member Two stays removed and Member One stays kept.
    let extra = f.backend.cached_extra(group_id.as_str());
    let edited: String = cached
        .lines()
        .filter(|line| !line.contains(m2.as_str()) && !line.contains("m2@example.com"))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";
    f.save_offline(&edited, extra.as_deref());
    let sets_before = f.faults.calls_seen("ContactCard/set");
    f.faults.on_next("ContactCard/set", Fault::DropResponse);
    f.upload_and_refresh();
    f.upload_and_refresh();
    assert_eq!(f.offline_state(group_id.as_str()), E_OFFLINE_STATE_SYNCED);
    assert_eq!(
        f.faults.calls_seen("ContactCard/set"),
        sets_before + 1,
        "base edit retry after lost response sends no second ContactCard/set"
    );
    let members = f
        .other
        .contact_get(&f.server.account_id(), std::slice::from_ref(&group_id))
        .unwrap()
        .list[0]
        .members
        .clone()
        .unwrap_or_default();
    assert!(members.contains_key(&uid1));
    assert!(!members.contains_key(&uid2));
}

#[test]
fn push_arriving_during_book_refresh_is_not_lost() {
    run_main_loop();
    let server = MockServer::builder().without_event_source().start();
    let account_id = server.account_id();
    let (book_id, first, second) = server.with_account_mut(account_id.clone(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let mut seed = |name: &str, email: &str| {
            let id = account.contact_cards.alloc_id();
            let mut card = ContactCard::simple(book_id.clone(), name, email);
            card.id = Some(id.clone());
            card.uid = Some(format!("urn:example:card:{}", id.as_str()));
            account.contact_cards.seed_with_id(id.clone(), card);
            id
        };
        let first = seed("First", "first@example.com");
        let second = seed("Second", "second@example.com");
        (book_id, first, second)
    });
    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();
    let other = Client::connect(server.origin(), Credentials::none()).unwrap();

    other
        .contact_update(
            &account_id,
            &first,
            json!({"notes": {"n1": {"note": "first-push"}}}),
        )
        .unwrap();
    let hold = server.hold_next_method_at("ContactCard/changes", HoldPoint::BeforeResponse);
    // SAFETY: live backend.
    unsafe { jmap_backend_book::backend::push_arrived(backend.raw) };
    hold.wait_until_held(GATE_TIMEOUT);

    other
        .contact_update(
            &account_id,
            &second,
            json!({"notes": {"n1": {"note": "second-push"}}}),
        )
        .unwrap();
    // SAFETY: live backend.
    unsafe { jmap_backend_book::backend::push_arrived(backend.raw) };
    hold.release();

    let (done_tx, done_rx) = mpsc::channel::<()>();
    // SAFETY: live backend.
    unsafe {
        e_book_backend_schedule_custom_operation(
            backend.raw.cast(),
            ptr::null_mut(),
            Some(tell_the_test),
            Box::into_raw(Box::new(done_tx)).cast(),
            None,
        );
    }
    done_rx
        .recv_timeout(GATE_TIMEOUT)
        .expect("both push refreshes completed");

    assert_eq!(
        backend.cached_contact_fields(first.as_str()).1.as_deref(),
        Some("first-push")
    );
    assert_eq!(
        backend.cached_contact_fields(second.as_str()).1.as_deref(),
        Some("second-push")
    );
}
