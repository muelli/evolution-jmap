// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Each test owns a private context on the test thread and invokes from another
// thread. GLib then puts the closure in the queue of the context.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use glib_sys::{
    GFALSE, GMainContext, g_main_context_acquire, g_main_context_iteration, g_main_context_new,
    g_main_context_pending, g_main_context_pop_thread_default, g_main_context_push_thread_default,
    g_main_context_release, g_main_context_unref,
};
use jmap_backend_core::invoke::{call_in, invoke_in, queue_in, wait_for_queued};

struct Context(*mut GMainContext);

// SAFETY: GLib documents `g_main_context_invoke_full` as thread-safe.
unsafe impl Send for Context {}

impl Context {
    /// A new context that the calling thread owns.
    fn owned() -> Self {
        // SAFETY: a new context, acquired by its only user.
        let context = unsafe { g_main_context_new() };
        assert_ne!(unsafe { g_main_context_acquire(context) }, GFALSE);
        Self(context)
    }

    /// Invoke `f` from another thread, so that `f` goes into the queue.
    fn invoke_from_thread(&self, f: impl FnOnce() + Send + 'static) {
        let context = Context(self.0);
        thread::spawn(move || {
            let context = context;
            // SAFETY: the test keeps the context alive until it joins this thread.
            unsafe { invoke_in(context.0, "invoke test", f) };
        })
        .join()
        .unwrap();
    }

    /// Iterate without blocking until `done`. Fail after five seconds.
    fn iterate_until(&self, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "the context never dispatched");
            // SAFETY: this thread owns the context.
            unsafe { g_main_context_iteration(self.0, GFALSE) };
        }
    }

    /// Release and free the context. GLib destroys the sources still in its queue.
    fn destroy(self) {
        // SAFETY: paired with `owned`; this is the last reference.
        unsafe {
            g_main_context_release(self.0);
            g_main_context_unref(self.0);
        }
    }
}

/// A value that reports its drop.
struct Signal(Arc<AtomicBool>);

impl Drop for Signal {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn the_closure_runs_one_time_on_the_thread_that_iterates() {
    let context = Context::owned();
    let runs = Arc::new(AtomicUsize::new(0));
    let ran_on = Arc::new(std::sync::Mutex::new(None));

    let (count, thread_id) = (runs.clone(), ran_on.clone());
    context.invoke_from_thread(move || {
        count.fetch_add(1, Ordering::SeqCst);
        *thread_id.lock().unwrap() = Some(thread::current().id());
    });
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "the closure must wait in the queue"
    );

    context.iterate_until(|| runs.load(Ordering::SeqCst) > 0);
    for _ in 0..10 {
        // SAFETY: this thread owns the context.
        unsafe { g_main_context_iteration(context.0, GFALSE) };
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(*ran_on.lock().unwrap(), Some(thread::current().id()));
    context.destroy();
}

#[test]
fn the_closure_is_dropped_after_it_runs() {
    let context = Context::owned();
    let dropped = Arc::new(AtomicBool::new(false));

    let signal = Signal(dropped.clone());
    context.invoke_from_thread(move || {
        let _signal = &signal;
    });
    context.iterate_until(|| dropped.load(Ordering::SeqCst));
    context.destroy();
}

#[test]
fn a_panic_stays_in_the_guard_and_the_context_continues() {
    let context = Context::owned();
    let after = Arc::new(AtomicBool::new(false));

    context.invoke_from_thread(|| panic!("a panic in an invoked closure"));
    let seen = after.clone();
    context.invoke_from_thread(move || seen.store(true, Ordering::SeqCst));

    context.iterate_until(|| after.load(Ordering::SeqCst));
    context.destroy();
}

#[test]
fn a_destroyed_context_drops_the_closure_without_running_it() {
    let context = Context::owned();
    let ran = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));

    let (seen, signal) = (ran.clone(), Signal(dropped.clone()));
    context.invoke_from_thread(move || {
        let _signal = &signal;
        seen.store(true, Ordering::SeqCst);
    });
    context.destroy();

    assert!(dropped.load(Ordering::SeqCst), "the closure must be freed");
    assert!(!ran.load(Ordering::SeqCst), "the closure must not run");
}

#[test]
fn the_wait_ends_after_the_sources_that_were_queued_before_it() {
    let context = Context::owned();
    let earlier = Arc::new(AtomicBool::new(false));
    let seen = earlier.clone();
    context.invoke_from_thread(move || seen.store(true, Ordering::SeqCst));

    let waiter = {
        let (context, earlier) = (Context(context.0), earlier.clone());
        thread::spawn(move || {
            let context = context;
            // SAFETY: the test keeps the context alive until it joins this thread.
            let ran = unsafe { wait_for_queued(context.0, Duration::from_secs(5)) };
            (ran, earlier.load(Ordering::SeqCst))
        })
    };
    context.iterate_until(|| waiter.is_finished());
    assert_eq!(waiter.join().unwrap(), (true, true));
    context.destroy();
}

/// One iteration dispatches only the ready sources of the highest priority.
/// Thus the wait source is still there after the iteration that runs the closure.
#[test]
fn the_wait_lets_a_closure_go_first_that_came_later() {
    type Sender = unsafe fn(*mut GMainContext, Arc<AtomicBool>);
    let senders: [Sender; 2] = [
        // SAFETY: the test keeps the context alive.
        |context, ran| unsafe {
            invoke_in(context, "invoke test", move || {
                ran.store(true, Ordering::SeqCst)
            })
        },
        // SAFETY: as above.
        |context, ran| unsafe {
            queue_in(context, "queue test", move || {
                ran.store(true, Ordering::SeqCst)
            })
        },
    ];
    for send_to in senders {
        let context = Context::owned();
        let waiter = {
            let context = Context(context.0);
            thread::spawn(move || {
                let context = context;
                // SAFETY: the test keeps the context alive until it joins this thread.
                unsafe { wait_for_queued(context.0, Duration::from_secs(5)) }
            })
        };
        // SAFETY: this thread owns the context.
        let pending = || unsafe { g_main_context_pending(context.0) } != GFALSE;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pending() {
            assert!(Instant::now() < deadline, "the wait source never came");
        }

        let ran = Arc::new(AtomicBool::new(false));
        let (other, flag) = (Context(context.0), ran.clone());
        thread::spawn(move || {
            let other = other;
            // SAFETY: the test keeps the context alive until it joins this thread.
            unsafe { send_to(other.0, flag) };
        })
        .join()
        .unwrap();
        // SAFETY: this thread owns the context.
        unsafe { g_main_context_iteration(context.0, GFALSE) };

        assert!(ran.load(Ordering::SeqCst), "the closure did not go first");
        assert!(pending(), "the wait ended together with the closure");
        context.iterate_until(|| waiter.is_finished());
        assert!(waiter.join().unwrap());
        context.destroy();
    }
}

#[test]
fn the_wait_gives_up_when_the_owner_does_not_iterate() {
    let context = Context::owned();
    let waiter = {
        let context = Context(context.0);
        thread::spawn(move || {
            let context = context;
            // SAFETY: the test keeps the context alive until it joins this thread.
            unsafe { wait_for_queued(context.0, Duration::from_millis(100)) }
        })
    };
    assert!(!waiter.join().unwrap(), "nothing iterated the context");
    context.destroy();
}

#[test]
fn a_queued_closure_waits_for_the_iteration_of_a_free_context() {
    // No thread owns the context, and it is the thread default of the caller.
    // `invoke_in` runs the closure at once in this case, `queue_in` does not.
    // SAFETY: a new context that only this test uses.
    let context = unsafe { g_main_context_new() };
    // SAFETY: a valid context, popped below on this thread.
    unsafe { g_main_context_push_thread_default(context) };
    let ran = Arc::new(AtomicBool::new(false));
    let flag = ran.clone();
    // SAFETY: the context lives until the unref below.
    unsafe {
        queue_in(context, "queue test", move || {
            flag.store(true, Ordering::SeqCst)
        })
    };
    let ran_at_once = ran.load(Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ran.load(Ordering::SeqCst) && Instant::now() < deadline {
        // SAFETY: a valid context. This thread acquires it for the iteration.
        unsafe { g_main_context_iteration(context, GFALSE) };
    }
    // SAFETY: paired with the push and the new above.
    unsafe {
        g_main_context_pop_thread_default(context);
        g_main_context_unref(context);
    }
    assert!(!ran_at_once, "the closure ran on the calling thread");
    assert!(
        ran.load(Ordering::SeqCst),
        "the iteration never ran the closure"
    );
}

#[test]
fn call_in_waits_for_the_result_of_the_closure() {
    let context = Context::owned();
    let shared = Context(context.0);
    let caller = thread::spawn(move || {
        let shared = shared;
        // SAFETY: the test keeps the context alive until it joins this thread.
        unsafe { call_in(shared.0, "call_in test", || thread::current().id()) }
    });
    context.iterate_until(|| caller.is_finished());
    assert_eq!(caller.join().unwrap(), Some(thread::current().id()));
    context.destroy();
}

#[test]
fn call_in_gives_nothing_when_the_closure_panics() {
    let context = Context::owned();
    // SAFETY: this thread owns the context, so the closure runs at once.
    let answer: Option<()> = unsafe { call_in(context.0, "call_in test", || panic!("on purpose")) };
    assert_eq!(answer, None);
    context.destroy();
}
