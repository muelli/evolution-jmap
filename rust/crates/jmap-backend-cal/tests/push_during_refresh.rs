// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A push that arrives while a scheduled refresh runs on a live
//! `ECalMetaBackend`. EDS drops a schedule request during a refresh.

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use eds_sys::{EBackend, ECalMetaBackend, e_backend_set_online};
use glib_sys::GFALSE;

use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

mod common;
use common::live::LiveCalBackend;

const WAIT: Duration = Duration::from_secs(30);
/// Runs the action of the push pump.
fn push_arrives(backend: &LiveCalBackend) {
    // SAFETY: `raw` is a live backend, owned by `backend`.
    unsafe { jmap_backend_cal::backend::push_arrived(backend.raw) };
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + WAIT;
    while std::time::Instant::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    eprintln!("timed out: {what}");
    false
}

#[test]
fn a_push_during_a_refresh_is_not_lost() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, first, second) = server.with_account_mut(account_id.clone(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let mut seed = |title: &str| {
            let id = account.calendar_events.alloc_id();
            let mut event =
                CalendarEvent::simple(cal_id.clone(), title, "2026-01-15T13:00:00", "PT30M");
            event.id = Some(id.clone());
            event.uid = Some(format!("urn:example:event:{}", id.as_str()));
            account.calendar_events.seed_with_id(id.clone(), event);
            id
        };
        let first = seed("First");
        let second = seed("Second");
        (cal_id, first, second)
    });
    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();
    let other = Client::connect(server.origin(), Credentials::none()).expect("second client");
    let description = |id: &jmap_proto::Id| {
        backend
            .cached_component_ical(id.as_str())
            .lines()
            .find(|line| line.starts_with("DESCRIPTION"))
            .map(|line| line.trim().to_owned())
    };

    // Change 1 and its push. The refresh stops after the server made the
    // `/changes` answer, before the client reads it.
    other
        .event_update(&account_id, &first, json!({"description": "first change"}))
        .expect("first change");
    let changes_before = count(&server, "CalendarEvent/changes");
    let hold = server.hold_next_method_at("CalendarEvent/changes", HoldPoint::BeforeResponse);
    push_arrives(&backend);
    hold.wait_until_held(WAIT);

    // Change 2 is to a different event. Its push arrives while that refresh runs.
    other
        .event_update(
            &account_id,
            &second,
            json!({"description": "second change"}),
        )
        .expect("second change");
    push_arrives(&backend);
    hold.release();

    assert!(
        wait_for("the first change in the cache", || description(&first)
            .is_some()),
        "the refresh did not finish"
    );
    let seen = wait_for("the second change in the cache", || {
        description(&second).is_some()
    });
    assert!(
        seen,
        "the push for the second change was dropped: the cache has {:?} for the second event, and {} `CalendarEvent/changes` ran after the first push",
        description(&second),
        count(&server, "CalendarEvent/changes") - changes_before,
    );
}

/// Seeds one calendar with one event and gives a backend that has it in the cache.
fn synced_backend(server: &MockServer) -> (Arc<LiveCalBackend>, jmap_proto::Id) {
    let (calendar_id, event) = server.with_account_mut(server.account_id(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event =
            CalendarEvent::simple(cal_id.clone(), "Only", "2026-01-15T13:00:00", "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        (cal_id, id)
    });
    let backend = Arc::new(LiveCalBackend::new(server, &calendar_id));
    backend.refresh();
    (backend, event)
}

/// Waits until the count of `method` calls is the same for 500 ms, then gives it.
fn settled_count(server: &MockServer, method: &str) -> usize {
    let mut last = count(server, method);
    loop {
        thread::sleep(Duration::from_millis(500));
        let now = count(server, method);
        if now == last {
            return now;
        }
        last = now;
    }
}

#[test]
fn a_push_with_no_refresh_in_progress_makes_one_refresh() {
    let server = MockServer::builder().start();
    let (backend, event) = synced_backend(&server);
    let other = Client::connect(server.origin(), Credentials::none()).expect("second client");
    other
        .event_update(
            &server.account_id(),
            &event,
            json!({"description": "changed"}),
        )
        .expect("change");
    let before = count(&server, "CalendarEvent/changes");

    push_arrives(&backend);

    assert!(
        wait_for("the change in the cache", || {
            backend
                .cached_component_ical(event.as_str())
                .contains("DESCRIPTION")
        }),
        "the push did not refresh the calendar"
    );
    assert_eq!(
        settled_count(&server, "CalendarEvent/changes") - before,
        1,
        "a push with no refresh in progress must not make a second refresh"
    );
}

#[test]
fn a_push_while_the_server_is_away_does_not_make_a_refresh_loop() {
    let server = MockServer::builder().start();
    let (backend, _event) = synced_backend(&server);
    // With no server, EDS keeps the backend offline and ends each refresh
    // before it asks for the changes.
    drop(server);
    // SAFETY: `raw` is a live backend.
    unsafe { e_backend_set_online(backend.raw.cast::<EBackend>(), GFALSE) };
    static COMPLETED: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn on_completed(_: *mut ECalMetaBackend, _: glib_sys::gpointer) {
        COMPLETED.fetch_add(1, Ordering::SeqCst);
    }
    // SAFETY: the handler has the signature of "refresh-completed".
    unsafe {
        gobject_sys::g_signal_connect_data(
            backend.raw.cast(),
            c"refresh-completed".as_ptr(),
            jmap_backend_core::callback::gcallback(
                on_completed as unsafe extern "C" fn(*mut ECalMetaBackend, glib_sys::gpointer),
            ),
            ptr::null_mut(),
            None,
            0,
        );
    }

    push_arrives(&backend);

    assert!(
        wait_for("the refresh to end", || COMPLETED.load(Ordering::SeqCst)
            >= 1),
        "no refresh ran"
    );
    let mut last = COMPLETED.load(Ordering::SeqCst);
    loop {
        thread::sleep(Duration::from_millis(500));
        let now = COMPLETED.load(Ordering::SeqCst);
        assert!(
            now <= 2,
            "one push made {now} refreshes with the server away"
        );
        if now == last {
            break;
        }
        last = now;
    }
}

fn count(server: &MockServer, method: &str) -> usize {
    server
        .method_calls()
        .iter()
        .filter(|name| name.as_str() == method)
        .count()
}
