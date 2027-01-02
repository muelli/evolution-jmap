// SPDX-FileCopyrightText: 2027 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Dropping a `LiveCalBackend` while EDS's 333 ms change-notification timeout
//! fires on the default `GMainContext` must not race inside GLib's
//! `g_source_remove` and `g_source_unref_internal`.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{e_cal_backend_notify_component_created, e_cal_component_new_from_string};
use gobject_sys::g_object_unref;
use jmap_mock::MockServer;

mod common;

use common::live::LiveCalBackend;

const EVENT_ICAL: &std::ffi::CStr = c"BEGIN:VEVENT\r\nUID:drop-race-1\r\nDTSTART:20260115T130000Z\r\nDTEND:20260115T133000Z\r\nSUMMARY:Ping\r\nEND:VEVENT\r\n";

#[test]
fn dropping_live_cal_backend_near_change_notify_timeout_does_not_race() {
    let server = Arc::new(MockServer::builder().start());
    let calendar_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Personal", true)
    });

    // Arm a batch of `LiveCalBackend` 333 ms change-notification timers back to
    // back and drop them across worker threads right as the default
    // `GMainContext` dispatches `notify_changes_timeout_cb`.
    for _batch in 0..3 {
        let mut backends: Vec<LiveCalBackend> = (0..48)
            .map(|_| {
                let backend = LiveCalBackend::new(&server, &calendar_id);
                backend.refresh();
                backend
            })
            .collect();

        let armed = Instant::now();
        for backend in &backends {
            // SAFETY: valid VEVENT string and live `ECalBackend`.
            unsafe {
                let comp = e_cal_component_new_from_string(EVENT_ICAL.as_ptr());
                assert!(!comp.is_null(), "e_cal_component_new_from_string");
                e_cal_backend_notify_component_created(backend.raw.cast(), comp);
                g_object_unref(comp.cast());
            }
        }

        // Wait until just before the first 333 ms timer fires.
        if let Some(wait) = Duration::from_millis(332).checked_sub(armed.elapsed()) {
            thread::sleep(wait);
        }

        let mut chunks: Vec<Vec<LiveCalBackend>> = (0..8).map(|_| Vec::new()).collect();
        for (idx, backend) in backends.drain(..).enumerate() {
            chunks[idx % 8].push(backend);
        }
        let handles: Vec<_> = chunks
            .into_iter()
            .enumerate()
            .map(|(worker, chunk)| {
                thread::spawn(move || {
                    thread::sleep(Duration::from_micros((worker as u64) * 300));
                    for backend in chunk {
                        drop(backend);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("worker thread finished");
        }
    }
}
