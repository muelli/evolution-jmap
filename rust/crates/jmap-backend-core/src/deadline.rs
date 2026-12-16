// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A `GCancellable` that cancels itself after a set time.
//!
//! Some EDS and Camel calls have no total timeout of their own. The OAuth 2.0
//! token fetch is one: its HTTP session has only an inactivity timeout, so a
//! server that sends a few bytes at a time holds the call with no end. A
//! caller with no cancellable of its own gives such a call a
//! [`DeadlineCancellable`], and the call ends at the deadline.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

use gio_sys::{GCancellable, g_cancellable_cancel, g_cancellable_new};
use gobject_sys::{g_object_ref, g_object_unref};

/// The timer thread's own reference to the cancellable.
struct TimerRef(*mut GCancellable);

// SAFETY: `GCancellable` is thread-safe, and the wrapper owns one reference.
unsafe impl Send for TimerRef {}

impl Drop for TimerRef {
    fn drop(&mut self) {
        // SAFETY: the reference that `DeadlineCancellable::new` took for the timer.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// A new `GCancellable` with a timer that cancels it. The drop stops the timer.
pub struct DeadlineCancellable {
    cancellable: *mut GCancellable,
    expired: Arc<AtomicBool>,
    /// The drop of the sender wakes the timer thread before the deadline.
    stop: Option<mpsc::Sender<()>>,
    timer: Option<JoinHandle<()>>,
}

impl DeadlineCancellable {
    /// A cancellable that cancels itself `total` from now.
    ///
    /// If the timer thread cannot start, the cancellable never fires: the
    /// call is then as it was with no deadline.
    pub fn new(total: Duration) -> Self {
        // SAFETY: a constructor with no arguments. This value owns the result.
        let cancellable = unsafe { g_cancellable_new() };
        // SAFETY: a live cancellable. The timer owns this second reference.
        let for_timer = TimerRef(unsafe { g_object_ref(cancellable.cast()).cast() });
        let expired = Arc::new(AtomicBool::new(false));
        let fired = Arc::clone(&expired);
        let (stop, stopped) = mpsc::channel::<()>();
        let timer = std::thread::Builder::new()
            .name("jmap-deadline".to_owned())
            .spawn(move || {
                let for_timer = for_timer;
                if stopped.recv_timeout(total) == Err(RecvTimeoutError::Timeout) {
                    fired.store(true, Ordering::SeqCst);
                    // SAFETY: the timer's own reference keeps the cancellable alive.
                    unsafe { g_cancellable_cancel(for_timer.0) };
                }
            })
            .inspect_err(|error| {
                tracing::warn!(%error, "no timer thread, so this call has no deadline");
            })
            .ok();
        Self {
            cancellable,
            expired,
            stop: Some(stop),
            timer,
        }
    }

    /// The cancellable. It stays alive while `self` is alive.
    pub fn as_ptr(&self) -> *mut GCancellable {
        self.cancellable
    }

    /// `true` when the deadline cancelled the call.
    pub fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }
}

impl Drop for DeadlineCancellable {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(timer) = self.timer.take() {
            let _ = timer.join();
        }
        // SAFETY: the reference from `g_cancellable_new`, released one time.
        unsafe { g_object_unref(self.cancellable.cast()) };
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gio_sys::g_cancellable_is_cancelled;
    use glib_sys::GFALSE;
    use gobject_sys::{
        GWeakRef, g_object_unref, g_weak_ref_clear, g_weak_ref_get, g_weak_ref_init,
    };

    use super::DeadlineCancellable;

    fn is_cancelled(deadline: &DeadlineCancellable) -> bool {
        // SAFETY: a live cancellable, owned by `deadline`.
        unsafe { g_cancellable_is_cancelled(deadline.as_ptr()) != GFALSE }
    }

    #[test]
    fn the_cancellable_fires_at_the_deadline_and_not_before() {
        let deadline = DeadlineCancellable::new(Duration::from_millis(300));
        assert!(!is_cancelled(&deadline) && !deadline.expired());

        let start = Instant::now();
        while !is_cancelled(&deadline) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the deadline did not cancel"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(start.elapsed() >= Duration::from_millis(250));
        assert!(deadline.expired());
    }

    #[test]
    fn a_drop_before_the_deadline_does_not_wait_for_it() {
        let start = Instant::now();
        let deadline = DeadlineCancellable::new(Duration::from_secs(600));
        assert!(!is_cancelled(&deadline));
        drop(deadline);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the drop waited for the timer"
        );
    }

    /// `true` when the cancellable of `deadline` is finalized after the drop of `deadline`.
    fn freed_after_drop(deadline: DeadlineCancellable) -> bool {
        // SAFETY: a zeroed `GWeakRef` is the documented initial state.
        let mut weak: GWeakRef = unsafe { std::mem::zeroed() };
        // SAFETY: a live cancellable, owned by `deadline`.
        unsafe { g_weak_ref_init(&mut weak, deadline.as_ptr().cast()) };
        drop(deadline);
        // SAFETY: `weak` was initialized above. A non-NULL result is a new reference.
        let alive = unsafe { g_weak_ref_get(&mut weak) };
        if !alive.is_null() {
            // SAFETY: the reference that `g_weak_ref_get` returned.
            unsafe { g_object_unref(alive) };
        }
        // SAFETY: `weak` was initialized above and is cleared one time.
        unsafe { g_weak_ref_clear(&mut weak) };
        alive.is_null()
    }

    #[test]
    fn a_drop_frees_the_cancellable_before_and_after_the_deadline() {
        let early = DeadlineCancellable::new(Duration::from_secs(600));
        assert!(
            freed_after_drop(early),
            "a drop before the deadline leaked it"
        );

        let late = DeadlineCancellable::new(Duration::from_millis(10));
        let start = Instant::now();
        while !late.expired() {
            assert!(start.elapsed() < Duration::from_secs(10), "no deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            freed_after_drop(late),
            "a drop after the deadline leaked it"
        );
    }
}
