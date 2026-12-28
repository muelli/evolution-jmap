// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A push refresh that waits for the server when the calendar goes offline,
//! on a live `ECalMetaBackend`.
//!
//! EDS queues the disconnect of "go offline" behind the refresh. The calendar
//! schedules its push refresh through EDS, which cancels that refresh.

mod common;

use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use common::live::LiveCalBackend;
use eds_sys::{
    EBackend, ECalBackend, e_backend_set_online, e_cal_backend_schedule_custom_operation,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, gpointer};
use jmap_backend_cal::backend::{JmapCalBackend, push_arrived};
use jmap_mock::{HoldPoint, MockServer};

const WAIT: Duration = Duration::from_secs(20);
/// The request timeout of the client is 30 s. A stop must not wait for it.
const PROMPT: Duration = Duration::from_secs(15);

unsafe extern "C" fn tell_the_test(
    _backend: *mut ECalBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // SAFETY: `user_data` is the boxed sender that `wait_for_the_queue` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
}

/// Waits until the backend ran each operation that is in its queue now.
fn wait_for_the_queue(backend: &LiveCalBackend) {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let data = Box::into_raw(Box::new(done_tx));
    // SAFETY: a live backend. The operation takes the box one time.
    unsafe {
        e_cal_backend_schedule_custom_operation(
            backend.raw.cast(),
            ptr::null_mut(),
            Some(tell_the_test),
            data.cast(),
            None,
        );
    }
    done_rx
        .recv_timeout(WAIT)
        .expect("the operation queue of the backend did not get empty");
}

#[test]
fn going_offline_stops_a_push_refresh_that_waits_for_the_server() {
    let server = MockServer::builder().start();
    let calendar_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Personal", true)
    });
    let backend = LiveCalBackend::new(&server, &calendar_id);
    backend.refresh();
    // The backend got online in `new`, and EDS scheduled a refresh for that.
    wait_for_the_queue(&backend);

    let hold = server.hold_next_method_at("CalendarEvent/changes", HoldPoint::BeforeResponse);
    // SAFETY: a live instance of `JmapCalBackend`.
    unsafe { push_arrived(backend.raw) };
    hold.wait_until_held(WAIT);

    // SAFETY: a live backend.
    unsafe { e_backend_set_online(backend.raw.cast::<EBackend>(), GFALSE) };

    // The disconnect of "go offline" is behind the refresh in the queue.
    // SAFETY: `raw` is a live instance of `JmapCalBackend`.
    let instance = unsafe { &*backend.raw.cast::<JmapCalBackend>() };
    let start = Instant::now();
    while instance.is_connected() {
        assert!(
            start.elapsed() < PROMPT,
            "the calendar stayed connected: the push refresh did not stop"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        hold.is_held(),
        "the server answered, so the test showed nothing"
    );
    hold.release();
}
