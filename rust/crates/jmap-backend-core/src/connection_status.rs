// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Corrects the connection status of a source after a failed connect.
//!
//! EDS sets the status to "connecting", calls `connect_sync`, and then sets it
//! to "disconnected". EDS does not send a status that the source has already.
//! The status of an earlier step can come back from the registry between the
//! two. If it is "disconnected", the registry never gets the last status and
//! keeps "connecting".
//!
//! The login of the account gives no credentials to such a source. Thus the
//! backend does not connect again when the server is back, and offline changes
//! wait. [`Attempt`] looks at the status some time after a failed connect.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use eds_sys::{
    E_SOURCE_CONNECTION_STATUS_CONNECTING, E_SOURCE_CONNECTION_STATUS_DISCONNECTED, ESource,
    e_source_get_connection_status, e_source_set_connection_status,
};
use glib_sys::{G_PRIORITY_LOW, G_SOURCE_REMOVE, g_timeout_add_full, gboolean, gpointer};
use gobject_sys::GObject;

use crate::object_data::ObjectData;
use crate::trampoline::guard;
use crate::weak::WeakBackend;

/// The time for the last status to come back from the registry.
const SETTLE: Duration = Duration::from_secs(1);

/// The number of connects of a source so far.
static ATTEMPTS: ObjectData<AtomicU64> = ObjectData::new(c"jmap-connect-attempts");

/// One connect of a source. If it does not succeed, its drop starts the check.
pub(crate) struct Attempt(Option<Check>);

/// What the timer needs.
struct Check {
    source: WeakBackend,
    /// The number of the connect that failed.
    attempt: u64,
}

impl Attempt {
    /// Counts a connect that starts now.
    ///
    /// # Safety
    ///
    /// `source` must be a live `ESource`, and no other connect of it runs.
    pub(crate) unsafe fn start(source: *mut ESource) -> Self {
        let object = source.cast::<GObject>();
        // SAFETY: a live GObject. Only this function sets the value, one time,
        // and the contract permits no second call at the same time.
        let attempts = unsafe {
            if ATTEMPTS.get(object).is_none() {
                ATTEMPTS.set(object, AtomicU64::new(0));
            }
            ATTEMPTS.get(object)
        };
        let attempt = attempts.map_or(0, |count| count.fetch_add(1, Ordering::Relaxed) + 1);
        // SAFETY: the caller holds a reference to the live source.
        let source = unsafe { WeakBackend::new(object) };
        Self(Some(Check { source, attempt }))
    }

    /// The connect succeeded, so there is nothing to check.
    pub(crate) fn succeed(mut self) {
        self.0 = None;
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let Some(check) = self.0.take() else {
            return;
        };
        let millis = u32::try_from(SETTLE.as_millis()).unwrap_or(u32::MAX);
        // EDS copies the status from the registry in an idle callback. After a
        // long wait of the main loop, that callback must run before the check.
        // SAFETY: GLib gives the box to `on_timer`, and then one time to
        // `free_check`. A timer can start on any thread.
        unsafe {
            g_timeout_add_full(
                G_PRIORITY_LOW,
                millis,
                Some(on_timer),
                Box::into_raw(Box::new(check)).cast(),
                Some(free_check),
            );
        }
    }
}

impl Check {
    /// Sets "disconnected" if the source is still "connecting" and no newer
    /// connect started.
    fn run(&self) {
        self.source.with_strong(|object| {
            let source = object.cast::<ESource>();
            // SAFETY: `with_strong` gives a live object, and it is the
            // `ESource` of `Attempt::start`.
            unsafe {
                let last = ATTEMPTS
                    .get(object)
                    .map(|count| count.load(Ordering::Relaxed));
                if last == Some(self.attempt)
                    && e_source_get_connection_status(source)
                        == E_SOURCE_CONNECTION_STATUS_CONNECTING
                {
                    tracing::debug!("a failed connect left its source connecting");
                    e_source_set_connection_status(source, E_SOURCE_CONNECTION_STATUS_DISCONNECTED);
                }
            }
        });
    }
}

/// A fired timer of [`Attempt`].
unsafe extern "C" fn on_timer(data: gpointer) -> gboolean {
    guard("connection status timer", (), || {
        // SAFETY: the `Check` of the drop, alive until `free_check`.
        unsafe { &*data.cast::<Check>() }.run();
    });
    G_SOURCE_REMOVE
}

/// The `GDestroyNotify` of the timer.
unsafe extern "C" fn free_check(data: gpointer) {
    // SAFETY: the box of the drop. GLib calls this one time.
    drop(unsafe { Box::from_raw(data.cast::<Check>()) });
}
