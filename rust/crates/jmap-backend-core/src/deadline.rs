// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A `GCancellable` that cancels itself after a set time.
//!
//! Some EDS and Camel calls have no total timeout of their own. The OAuth 2.0
//! token fetch is one: its HTTP session has only an inactivity timeout, so a
//! server that sends a few bytes at a time holds the call with no end. A
//! caller gives such a call a [`DeadlineCancellable`], and the call ends at
//! the deadline. [`DeadlineCancellable::following`] also ends it at a cancel
//! of the caller's own cancellable.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

use gio_sys::{
    GCancellable, g_cancellable_cancel, g_cancellable_connect, g_cancellable_disconnect,
    g_cancellable_new,
};
use glib_sys::gpointer;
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

/// The `cancelled` handler on the parent: it cancels the child in `data`.
unsafe extern "C" fn cancel_child(_parent: *mut GCancellable, data: gpointer) {
    // SAFETY: `data` is the child reference that `following` gave to the handler.
    unsafe { g_cancellable_cancel(data.cast()) };
}

/// Releases the child reference of the `cancelled` handler.
unsafe extern "C" fn release_child(data: gpointer) {
    // SAFETY: the child reference that `following` gave to the handler, released one time.
    unsafe { g_object_unref(data.cast()) };
}

/// A new `GCancellable` with a timer that cancels it. The drop stops the timer.
pub struct DeadlineCancellable {
    cancellable: *mut GCancellable,
    /// The caller's cancellable (one reference) and the handler that follows it.
    parent: Option<(*mut GCancellable, std::ffi::c_ulong)>,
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
            parent: None,
            expired,
            stop: Some(stop),
            timer,
        }
    }

    /// A cancellable that cancels itself `total` from now, or when `parent` is cancelled.
    ///
    /// A NULL `parent` gives the same result as [`Self::new`].
    ///
    /// # Safety
    ///
    /// `parent` must be NULL or a valid `GCancellable`.
    pub unsafe fn following(parent: *mut GCancellable, total: Duration) -> Self {
        let mut deadline = Self::new(total);
        if parent.is_null() {
            return deadline;
        }
        // SAFETY: a valid parent by this function's contract, and a live child.
        // The handler owns the second child reference until `release_child`.
        // GLib calls the handler at once when the parent is already cancelled.
        let handler = unsafe {
            let handler = g_cancellable_connect(
                parent,
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(*mut GCancellable, gpointer),
                    unsafe extern "C" fn(),
                >(cancel_child)),
                g_object_ref(deadline.cancellable.cast()).cast(),
                Some(release_child),
            );
            g_object_ref(parent.cast());
            handler
        };
        deadline.parent = Some((parent, handler));
        deadline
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
        if let Some((parent, handler)) = self.parent.take() {
            // SAFETY: the parent reference that `following` took, released one
            // time. The disconnect waits for a handler that runs on another thread.
            unsafe {
                g_cancellable_disconnect(parent, handler);
                g_object_unref(parent.cast());
            }
        }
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

    /// A new `GCancellable` that the test owns, released on drop.
    struct Parent(*mut gio_sys::GCancellable);

    impl Parent {
        fn new() -> Self {
            // SAFETY: a constructor with no arguments. `Parent` owns the result.
            Self(unsafe { gio_sys::g_cancellable_new() })
        }

        fn cancel(&self) {
            // SAFETY: a live cancellable, owned by `self`.
            unsafe { gio_sys::g_cancellable_cancel(self.0) };
        }
    }

    impl Drop for Parent {
        fn drop(&mut self) {
            // SAFETY: the reference from `g_cancellable_new`, released one time.
            unsafe { g_object_unref(self.0.cast()) };
        }
    }

    // SAFETY: `GCancellable` is thread-safe, and the test keeps the owner alive.
    unsafe impl Send for Parent {}
    // SAFETY: as above.
    unsafe impl Sync for Parent {}

    #[test]
    fn a_cancel_of_the_parent_cancels_the_deadline_before_its_time() {
        let parent = Parent::new();
        // SAFETY: a live parent.
        let deadline =
            unsafe { DeadlineCancellable::following(parent.0, Duration::from_secs(600)) };
        assert!(!is_cancelled(&deadline));

        std::thread::scope(|scope| {
            scope.spawn(|| parent.cancel());
        });
        assert!(
            is_cancelled(&deadline),
            "the parent's cancel did not reach the deadline"
        );
        assert!(
            !deadline.expired(),
            "a cancel of the parent is not the deadline"
        );
    }

    #[test]
    fn a_parent_that_is_already_cancelled_cancels_the_deadline_at_once() {
        let parent = Parent::new();
        parent.cancel();
        // SAFETY: a live parent.
        let deadline =
            unsafe { DeadlineCancellable::following(parent.0, Duration::from_secs(600)) };
        assert!(is_cancelled(&deadline));
        assert!(
            freed_after_drop(deadline),
            "the handler kept the cancellable"
        );
    }

    #[test]
    fn the_deadline_with_a_parent_fires_at_its_time_and_leaves_the_parent() {
        let parent = Parent::new();
        // SAFETY: a live parent.
        let deadline =
            unsafe { DeadlineCancellable::following(parent.0, Duration::from_millis(50)) };
        let start = Instant::now();
        // The timer sets `expired` before it cancels, so wait for the cancel.
        while !is_cancelled(&deadline) {
            assert!(start.elapsed() < Duration::from_secs(10), "no deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(deadline.expired());
        // SAFETY: a live cancellable, owned by `parent`.
        assert_eq!(unsafe { g_cancellable_is_cancelled(parent.0) }, GFALSE);
    }

    #[test]
    fn a_drop_disconnects_from_the_parent_and_frees_the_cancellable() {
        let parent = Parent::new();
        // SAFETY: a live parent.
        let deadline =
            unsafe { DeadlineCancellable::following(parent.0, Duration::from_secs(600)) };
        assert!(
            freed_after_drop(deadline),
            "the handler on the parent kept the cancellable"
        );
        // A handler that stayed connected would cancel a freed cancellable here.
        parent.cancel();
    }

    #[test]
    fn a_null_parent_gives_a_plain_deadline() {
        // SAFETY: NULL is allowed.
        let deadline = unsafe {
            DeadlineCancellable::following(std::ptr::null_mut(), Duration::from_secs(600))
        };
        assert!(!is_cancelled(&deadline));
        assert!(freed_after_drop(deadline));
    }
}
