// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verifies that a push refresh still runs after the main-loop wait times out
//! when nothing iterates the default GLib `GMainContext`.
//!
//! Kept in its own test binary because `push_refresh_cancel.rs` starts a
//! process-wide thread iterating the default main context.

mod common;

use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use common::live::LiveBookBackend;
use eds_sys::{EBookBackend, e_book_backend_schedule_custom_operation};
use gio_sys::GCancellable;
use glib_sys::{GError, gpointer};
use jmap_backend_book::backend::push_arrived;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::contacts::ContactCard;

const WAIT: Duration = Duration::from_secs(12);

unsafe extern "C" fn noop_operation(
    _backend: *mut EBookBackend,
    _user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
}

unsafe extern "C" fn notify_freed(user_data: gpointer) {
    // SAFETY: `user_data` is the boxed sender passed by `wait_for_the_queue`.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
}

fn wait_for_the_queue(backend: &LiveBookBackend) {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let data = Box::into_raw(Box::new(done_tx));
    // SAFETY: live backend; EDS invokes `notify_freed` once after the operation completes.
    unsafe {
        e_book_backend_schedule_custom_operation(
            backend.raw.cast(),
            ptr::null_mut(),
            Some(noop_operation),
            data.cast(),
            Some(notify_freed),
        );
    }
    let deadline = Instant::now() + WAIT;
    while done_rx.try_recv().is_err() {
        assert!(
            Instant::now() < deadline,
            "the backend operation queue did not drain"
        );
        // SAFETY: NULL is the global default GMainContext; non-blocking iteration.
        while unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), glib_sys::GFALSE) }
            != glib_sys::GFALSE
        {}
        thread::sleep(Duration::from_millis(10));
    }
    // Drain any remaining idle completion callbacks queued on the default context.
    // SAFETY: NULL is the global default GMainContext; non-blocking drain.
    while unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), glib_sys::GFALSE) }
        != glib_sys::GFALSE
    {}
}

#[test]
fn push_refresh_still_runs_when_the_main_loop_does_not_iterate() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });

    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    // Drain the initial refresh EDS scheduled when `LiveBookBackend::new` set online,
    // iterating the default GMainContext so EDS's GSimpleAsyncResult/GTask completion
    // callbacks run and release the backend's serial queue.
    wait_for_the_queue(&backend);
    // SAFETY: NULL is the global default GMainContext; non-blocking drain.
    while unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), glib_sys::GFALSE) }
        != glib_sys::GFALSE
    {}

    let new_id = Client::connect(server.origin(), Credentials::none())
        .expect("client connect")
        .contact_create(
            &account_id,
            &ContactCard::simple(book_id.clone(), "Grace Hopper", "grace@example.com"),
        )
        .expect("create contact")
        .id
        .expect("server assigned id");

    // Hold ownership of the default GMainContext on this thread without iterating
    // it so `wait_for_queued` cannot acquire the context and times out after
    // `MAIN_LOOP_WAIT` (5 s); the push refresh must still proceed.
    // SAFETY: NULL is the global default GMainContext; released below.
    let acquired = unsafe { glib_sys::g_main_context_acquire(ptr::null_mut()) };
    assert_ne!(
        acquired,
        glib_sys::GFALSE,
        "test thread must acquire default GMainContext"
    );

    let started = Instant::now();
    // SAFETY: `backend.raw` is a live `JmapBookBackend`.
    unsafe { push_arrived(backend.raw) };

    let deadline = Instant::now() + WAIT;
    while backend.try_cached_contact_vcard(new_id.as_str()).is_none() {
        assert!(
            Instant::now() < deadline,
            "push refresh did not fetch the contact after the main-loop wait timed out (calls={:?})",
            server.method_calls()
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "push refresh finished before MAIN_LOOP_WAIT elapsed ({:?}), so the timeout branch did not run",
        started.elapsed()
    );

    // SAFETY: releases the default GMainContext acquired above.
    unsafe { glib_sys::g_main_context_release(ptr::null_mut()) };
}
