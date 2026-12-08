// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Deterministic concurrency tests for contact saves racing with refreshes on
//! a live `EBookMetaBackend` and `EBookCache`.

use std::ffi::CString;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use eds_sys::compat::e_vcard_to_string_vcard_30;
use eds_sys::{E_CONTACT_EMAIL_1, E_CONTACT_FULL_NAME, e_contact_set};
use glib_sys::g_free;
use gobject_sys::{g_object_ref, g_object_unref};
use jmap_backend_core::marshal::read_string;
use jmap_book_sync::edit_base;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::contacts::ContactCard;
use serde_json::json;

mod common;
use common::live::LiveBookBackend;

const WAIT: Duration = Duration::from_secs(5);

fn with_field(vcard: &str, field: eds_sys::EContactField, value: &str) -> String {
    let c_vcard = CString::new(vcard).expect("vcard cstring");
    let contact = unsafe { eds_sys::e_contact_new_from_vcard(c_vcard.as_ptr()) };
    assert!(!contact.is_null(), "e_contact_new_from_vcard failed");
    let c_value = CString::new(value).expect("value cstring");
    unsafe {
        e_contact_set(contact, field, c_value.as_ptr().cast());
        let raw = e_vcard_to_string_vcard_30(contact.cast());
        let out = read_string(raw).expect("rendered vcard");
        g_free(raw.cast());
        g_object_unref(contact.cast());
        out
    }
}

/// Drives the deterministic interleaving where a save has loaded v2 without the
/// cache lock while a refresh holds the cache write lock at `ContactCard/changes`,
/// runs `third_party_mutation` on the server, then releases the refresh.
fn run_save_refresh_interleaving(
    server: &MockServer,
    backend: &Arc<LiveBookBackend>,
    v2_vcard: String,
    third_party_mutation: impl FnOnce(),
) -> Result<Option<String>, String> {
    let set_hold = server.hold_next_method("ContactCard/set");

    let save_backend = Arc::clone(backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_contact(&v2_vcard);
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");

    let refresh_backend = Arc::clone(backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    let get_after_set = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
    let get_in_load = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);

    set_hold.release();

    get_after_set.wait_until_held(WAIT);
    get_after_set.release();
    if get_in_load.try_wait_until_held(Duration::from_secs(1)) {
        get_in_load.release();
    } else {
        drop(get_in_load);
    }

    assert!(
        save_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "save should be blocked on the cache lock while refresh holds it"
    );

    third_party_mutation();
    changes_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let save_result = save_rx.recv_timeout(WAIT).expect("save finishes");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
    save_result
}

#[test]
fn save_racing_with_refresh_does_not_leave_stale_contact_in_cache() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id.clone(), "Alice Adams", "alice@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book_id, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let v1_vcard = backend.cached_contact_vcard(contact_id.as_str());
    let v2_vcard = with_field(&v1_vcard, E_CONTACT_EMAIL_1, "alice@local.example");

    let returned_note = run_save_refresh_interleaving(&server, &backend, v2_vcard, || {
        Client::connect(server.origin(), Credentials::none())
            .expect("connect third-party client")
            .contact_update(
                &account_id,
                &contact_id,
                json!({"notes": {"n1": {"note": "Remote v3 note"}}}),
            )
            .expect("third-party v3 edit");
    })
    .expect("save should succeed");

    assert_eq!(
        returned_note.as_deref(),
        Some("Remote v3 note"),
        "out_contacts returned by modify_contacts_sync should reflect reconciled v3"
    );

    // Refresh once more: incremental sync must stay consistent with v3.
    backend.refresh();
    let (email_after_refresh, note_after_refresh) =
        backend.cached_contact_fields(contact_id.as_str());
    let extra_after_refresh = backend.cached_extra(contact_id.as_str());

    assert_eq!(email_after_refresh.as_deref(), Some("alice@local.example"));
    assert_eq!(
        note_after_refresh.as_deref(),
        Some("Remote v3 note"),
        "cache kept stale v2 instead of v3 after save raced with refresh"
    );

    // Extra must keep v3 so an editor that opened v3 can save without OutOfSync.
    let v3_vcard = backend.cached_contact_vcard(contact_id.as_str());
    let (_plain, v3_stamp) = edit_base::unstamp(&v3_vcard);
    assert!(
        edit_base::base_for(extra_after_refresh.as_deref(), v3_stamp.as_deref()).is_ok(),
        "extra lost v3 stamp {v3_stamp:?}: extra={extra_after_refresh:?}"
    );

    // Follow-up edit from the v3 copy succeeds cleanly and preserves both properties.
    let v4_vcard = with_field(&v3_vcard, E_CONTACT_FULL_NAME, "Alice A. Adams");
    backend
        .modify_contact(&v4_vcard)
        .expect("edit from v3 copy should succeed without OutOfSync");
    let (final_email, final_note) = backend.cached_contact_fields(contact_id.as_str());
    assert_eq!(final_email.as_deref(), Some("alice@local.example"));
    assert_eq!(final_note.as_deref(), Some("Remote v3 note"));
}

#[test]
fn save_racing_with_refresh_removes_contact_deleted_remotely() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id.clone(), "Bob Brown", "bob@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book_id, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let v1_vcard = backend.cached_contact_vcard(contact_id.as_str());
    let v2_vcard = with_field(&v1_vcard, E_CONTACT_EMAIL_1, "bob@local.example");

    run_save_refresh_interleaving(&server, &backend, v2_vcard, || {
        Client::connect(server.origin(), Credentials::none())
            .expect("connect third-party client")
            .contact_destroy(&account_id, &contact_id)
            .expect("third-party delete");
    })
    .expect("save should complete");

    backend.refresh();
    assert!(
        backend
            .try_cached_contact_vcard(contact_id.as_str())
            .is_none(),
        "cache kept a zombie contact after remote delete raced with save"
    );
}

/// Drives the deterministic interleaving where a create has saved and loaded v1
/// without the cache lock while a refresh holds the cache write lock at
/// `ContactCard/changes`, runs `third_party_mutation` on the newly assigned ID,
/// then releases the refresh.
fn run_create_refresh_interleaving(
    server: &MockServer,
    account_id: &jmap_proto::Id,
    backend: &Arc<LiveBookBackend>,
    new_vcard: String,
    third_party_mutation: impl FnOnce(&jmap_proto::Id),
) -> Result<(String, Option<String>), String> {
    let set_hold = server.hold_next_method("ContactCard/set");

    let create_backend = Arc::clone(backend);
    let (create_tx, create_rx) = mpsc::channel();
    let create_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the duration of the worker call.
        unsafe { g_object_ref(create_backend.raw.cast()) };
        let result = create_backend.create_contact(&new_vcard);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(create_backend.raw.cast()) };
        create_tx.send(result).expect("send create result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");

    let refresh_backend = Arc::clone(backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the duration of the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    let get_after_set = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
    let get_in_load = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);

    set_hold.release();

    get_after_set.wait_until_held(WAIT);
    get_after_set.release();
    if get_in_load.try_wait_until_held(Duration::from_secs(1)) {
        get_in_load.release();
    } else {
        drop(get_in_load);
    }

    assert!(
        create_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "create should be blocked on the cache lock while refresh holds it"
    );

    let created_id = server.with_account(account_id.clone(), |account| {
        account
            .contact_cards
            .iter()
            .next()
            .map(|(id, _)| id.clone())
            .expect("created contact present on mock server")
    });

    third_party_mutation(&created_id);
    changes_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let create_result = create_rx.recv_timeout(WAIT).expect("create finishes");
    create_thread.join().expect("create thread joins");
    refresh_thread.join().expect("refresh thread joins");
    create_result
}

#[test]
fn create_racing_with_refresh_does_not_leave_stale_contact_in_cache() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let new_vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-local-create-1\r\nFN:Clara Chen\r\nEMAIL:clara@local.example\r\nEND:VCARD\r\n".to_owned();

    let (created_uid, returned_note) =
        run_create_refresh_interleaving(&server, &account_id, &backend, new_vcard, |created_id| {
            Client::connect(server.origin(), Credentials::none())
                .expect("connect third-party client")
                .contact_update(
                    &account_id,
                    created_id,
                    json!({"notes": {"n1": {"note": "Remote v2 note"}}}),
                )
                .expect("third-party v2 edit");
        })
        .expect("create should succeed");

    assert_ne!(
        created_uid, "pas-id-local-create-1",
        "server should assign a new identifier"
    );
    assert_eq!(
        returned_note.as_deref(),
        Some("Remote v2 note"),
        "out_contacts returned by create_contacts_sync should reflect reconciled v2"
    );

    backend.refresh();
    let (email_after_refresh, note_after_refresh) = backend.cached_contact_fields(&created_uid);
    let extra_after_refresh = backend.cached_extra(&created_uid);

    assert_eq!(email_after_refresh.as_deref(), Some("clara@local.example"));
    assert_eq!(
        note_after_refresh.as_deref(),
        Some("Remote v2 note"),
        "cache kept stale v1 instead of v2 after create raced with refresh"
    );

    let v2_vcard = backend.cached_contact_vcard(&created_uid);
    let (_plain, v2_stamp) = edit_base::unstamp(&v2_vcard);
    assert!(
        edit_base::base_for(extra_after_refresh.as_deref(), v2_stamp.as_deref()).is_ok(),
        "extra lost v2 stamp {v2_stamp:?}: extra={extra_after_refresh:?}"
    );

    let v3_vcard = with_field(&v2_vcard, E_CONTACT_FULL_NAME, "Clara C. Chen");
    backend
        .modify_contact(&v3_vcard)
        .expect("edit from v2 copy should succeed without OutOfSync");
    let (final_email, final_note) = backend.cached_contact_fields(&created_uid);
    assert_eq!(final_email.as_deref(), Some("clara@local.example"));
    assert_eq!(final_note.as_deref(), Some("Remote v2 note"));
}

#[test]
fn create_racing_with_refresh_removes_contact_deleted_remotely() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let new_vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-local-create-2\r\nFN:Dora Diaz\r\nEMAIL:dora@local.example\r\nEND:VCARD\r\n".to_owned();

    let (created_uid, _) =
        run_create_refresh_interleaving(&server, &account_id, &backend, new_vcard, |created_id| {
            Client::connect(server.origin(), Credentials::none())
                .expect("connect third-party client")
                .contact_destroy(&account_id, created_id)
                .expect("third-party delete");
        })
        .expect("create should complete");

    backend.refresh();
    assert!(
        backend.try_cached_contact_vcard(&created_uid).is_none(),
        "cache kept a zombie contact after remote delete raced with create"
    );
}
