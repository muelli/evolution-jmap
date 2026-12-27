// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The answer of a worker thread, delivered on the GLib main loop.
//!
//! All features in this crate have the same structure:
//!
//! 1. A callback starts on the main loop.
//! 2. The JMAP round trip must not block the main loop.
//! 3. The answer must go back to the main loop, where code can change
//!    widgets, but only if the widget still exists.
//!
//! jmap-backend-core has the two halves ([`WeakBackend`], [`guard`]). It has
//! no connection between them, because worker threads control EDS backends,
//! and the main loop controls a UI. This module is that connection.
//!
//! Here, "main loop" is the global default `GMainContext`. In Evolution, the
//! GTK main loop owns it. In a process where nothing owns it (a test), GLib
//! runs an invoked function on the calling thread. Thus every GTK test of
//! this crate runs on `gtk_test_main`'s thread, which owns the
//! context and supplies the queue that the shell supplies.

use std::ffi::CStr;
use std::ptr;

use glib_sys::{G_PRIORITY_DEFAULT_IDLE, GFALSE, g_idle_add_full, gboolean, gpointer};
use gobject_sys::GObject;
use jmap_backend_core::i18n::{N_, translate};
use jmap_backend_core::invoke::invoke_in;
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;

use crate::link::LoadOutcome;

const WORKER_PANICKED: &CStr =
    N_(c"An internal error stopped the request. The log has the details.");

/// The user's text for a worker thread that panicked.
pub(crate) fn worker_panicked_message() -> String {
    translate(WORKER_PANICKED)
}

/// An answer that can also report a panic of its worker thread.
///
/// With it, `finish` always runs, and a page always clears its busy state.
pub trait WorkerAnswer {
    /// The answer for a worker that panicked. `message` is for the user.
    fn worker_panicked(message: String) -> Self;
}

impl<T> WorkerAnswer for Result<T, String> {
    fn worker_panicked(message: String) -> Self {
        Err(message)
    }
}

impl<T> WorkerAnswer for LoadOutcome<T> {
    fn worker_panicked(message: String) -> Self {
        LoadOutcome::Failed(message)
    }
}

/// Run `f` once on the global main context, panic-guarded.
pub fn on_main<F>(f: F)
where
    F: FnOnce() + Send + 'static,
{
    // SAFETY: NULL identifies the global main context.
    unsafe { invoke_in(ptr::null_mut(), "jmap-ui main-loop dispatch", f) };
}

/// A closure for [`after_signal`], with a weak reference to its object.
struct Deferred {
    object: WeakBackend,
    label: &'static str,
    f: Option<Box<dyn FnOnce(*mut GObject)>>,
}

/// Run `f(object)` from an idle callback, if `object` is still alive then.
///
/// AT-SPI `doAction`, which screen readers use, runs a signal handler inside
/// the a11y bus dispatch. A modal dialog that runs there deadlocks at the
/// first key press. Thus a handler that opens a modal dialog returns first
/// and opens it from here.
///
/// # Safety
///
/// `object` must be a live `GObject`, on the main thread.
pub unsafe fn after_signal<F>(object: *mut GObject, label: &'static str, f: F)
where
    F: FnOnce(*mut GObject) + 'static,
{
    let deferred = Box::new(Deferred {
        // SAFETY: live, on the main thread, per the contract.
        object: unsafe { WeakBackend::new(object) },
        label,
        f: Some(Box::new(f)),
    });
    // SAFETY: GLib calls `run_deferred` once, then `drop_deferred` once.
    unsafe {
        g_idle_add_full(
            G_PRIORITY_DEFAULT_IDLE,
            Some(run_deferred),
            Box::into_raw(deferred).cast(),
            Some(drop_deferred),
        );
    }
}

unsafe extern "C" fn run_deferred(data: gpointer) -> gboolean {
    // SAFETY: the box of `after_signal`, alive until `drop_deferred`.
    let deferred = unsafe { &mut *data.cast::<Deferred>() };
    if let Some(f) = deferred.f.take() {
        let object = &deferred.object;
        guard(deferred.label, (), || {
            object.with_strong(f);
        });
    }
    GFALSE
}

unsafe extern "C" fn drop_deferred(data: gpointer) {
    // SAFETY: the box of `after_signal`, and GLib calls this once.
    drop(unsafe { Box::from_raw(data.cast::<Deferred>()) });
}

/// Run `work` on its own thread, then run `finish(object, answer)` on the
/// global main context. If `object` is finalized before that, do not run
/// `finish`.
///
/// The weak reference makes a closed composer or settings page unreachable,
/// not a dangling pointer.
///
/// A panic guard wraps `work`: it logs a panic and gives `finish` the
/// [`WorkerAnswer::worker_panicked`] answer.
///
/// # Safety
///
/// `object` must be a valid `GObject`. The caller must hold a strong
/// reference to it for the duration of this call.
pub unsafe fn spawn_for<T, W, F>(object: *mut GObject, work: W, finish: F)
where
    T: WorkerAnswer + Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    F: FnOnce(*mut GObject, T) + Send + 'static,
{
    // SAFETY: valid, with a strong reference, by the contract of this function.
    let weak = unsafe { WeakBackend::new(object) };
    std::thread::spawn(move || {
        let answer = guard("jmap-ui worker", None, || Some(work()))
            .unwrap_or_else(|| T::worker_panicked(worker_panicked_message()));
        on_main(move || {
            weak.with_strong(|object| finish(object, answer));
        });
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use glib_sys::{GFALSE, g_main_context_iteration};
    use gobject_sys::{G_TYPE_OBJECT, g_object_new_with_properties, g_object_unref};

    use super::*;

    /// Iterate without blocking until `done`. Fail after five seconds.
    ///
    /// The caller runs on the GTK test thread
    /// (`gtk_test_main`), which owns the global main context, as
    /// the Evolution main loop owns it. Thus a worker thread puts its answer
    /// in a queue, and this iteration is what delivers it.
    fn iterate_until(done: &AtomicBool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "main loop never delivered");
            // SAFETY: this thread owns the context.
            unsafe { g_main_context_iteration(ptr::null_mut(), GFALSE) };
            std::thread::yield_now();
        }
    }

    /// An answer that reports its drop. With it, the dead-object test can see
    /// that the dispatch ran and discarded the answer.
    struct Signal(Arc<AtomicBool>);

    impl Drop for Signal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn plain_object() -> *mut GObject {
        // SAFETY: no properties, so the count is zero and both arrays are NULL.
        unsafe { g_object_new_with_properties(G_TYPE_OBJECT, 0, ptr::null_mut(), ptr::null()) }
    }

    #[test]
    fn the_answer_reaches_a_live_object_on_the_main_loop() {
        crate::gtk_test_main::run(|| {
            let object = plain_object();
            let finished = Arc::new(AtomicBool::new(false));

            let seen = finished.clone();
            // SAFETY: a new object, with one reference held here.
            unsafe {
                spawn_for(
                    object,
                    || Ok::<_, String>(6 * 7),
                    move |_, answer| {
                        assert_eq!(answer, Ok(42));
                        seen.store(true, Ordering::SeqCst);
                    },
                );
            }
            iterate_until(&finished);

            // SAFETY: this releases the reference of this test.
            unsafe { g_object_unref(object) };
        });
    }

    #[test]
    fn a_panic_in_the_worker_reaches_finish_as_an_error() {
        crate::gtk_test_main::run(|| {
            let object = plain_object();
            let finished = Arc::new(AtomicBool::new(false));

            let seen = finished.clone();
            // SAFETY: a new object, with one reference held here.
            unsafe {
                spawn_for(
                    object,
                    || -> Result<i32, String> { panic!("worker bug") },
                    move |_, answer: Result<i32, String>| {
                        let message = answer.expect_err("a panic must not look like success");
                        assert!(!message.is_empty());
                        seen.store(true, Ordering::SeqCst);
                    },
                );
            }
            iterate_until(&finished);

            // SAFETY: this releases the reference of this test.
            unsafe { g_object_unref(object) };
        });
    }

    #[test]
    fn a_dead_object_receives_nothing() {
        crate::gtk_test_main::run(|| {
            let object = plain_object();
            let dispatched = Arc::new(AtomicBool::new(false));
            let finished = Arc::new(AtomicBool::new(false));

            let (release, held) = mpsc::channel::<()>();
            let signal = Signal(dispatched.clone());
            let seen = finished.clone();
            // SAFETY: a new object, with one reference held here.
            unsafe {
                spawn_for(
                    object,
                    move || {
                        // Wait until the object is finalized. The test checks this order.
                        held.recv().unwrap();
                        Ok::<_, String>(signal)
                    },
                    move |_, _| seen.store(true, Ordering::SeqCst),
                );
            }

            // SAFETY: this releases the reference of this test, the last one.
            unsafe { g_object_unref(object) };
            release.send(()).unwrap();

            // The drop of the answer shows that the dispatch delivered and discarded it.
            iterate_until(&dispatched);
            assert!(
                !finished.load(Ordering::SeqCst),
                "finish must not run for an object that is gone"
            );
        });
    }

    #[test]
    fn after_signal_runs_later_on_the_main_loop() {
        crate::gtk_test_main::run(|| {
            let object = plain_object();
            let ran = Arc::new(AtomicBool::new(false));

            let seen = ran.clone();
            // SAFETY: a new object, with one reference held here.
            unsafe { after_signal(object, "test", move |_| seen.store(true, Ordering::SeqCst)) };
            assert!(
                !ran.load(Ordering::SeqCst),
                "the closure must not run inside the signal"
            );
            iterate_until(&ran);

            // SAFETY: this releases the reference of this test.
            unsafe { g_object_unref(object) };
        });
    }

    #[test]
    fn after_signal_skips_a_finalized_object() {
        crate::gtk_test_main::run(|| {
            let object = plain_object();
            let dropped = Arc::new(AtomicBool::new(false));
            let ran = Arc::new(AtomicBool::new(false));

            let signal = Signal(dropped.clone());
            let seen = ran.clone();
            // SAFETY: a new object, with one reference held here.
            unsafe {
                after_signal(object, "test", move |_| {
                    let _signal = &signal;
                    seen.store(true, Ordering::SeqCst);
                });
            }
            // SAFETY: this releases the last reference, before the idle runs.
            unsafe { g_object_unref(object) };

            iterate_until(&dropped);
            assert!(
                !ran.load(Ordering::SeqCst),
                "the closure must not run for a finalized object"
            );
        });
    }
}
