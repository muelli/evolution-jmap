// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests for the undo window of a delete on the EDS side: `defer` on a real
// `ESource`, and `settle` and `watch` on a fake child that records its calls.

use std::ffi::CString;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use eds_sys::{
    ESource, e_source_get_enabled, e_source_new_with_uid, e_source_ref_main_context,
    e_source_set_enabled,
};
use glib_sys::{
    GFALSE, GMainContext, GTRUE, g_main_context_acquire, g_main_context_iteration,
    g_main_context_new, g_main_context_release, g_main_context_unref, gboolean, gpointer,
};
use gobject_sys::{g_object_unref, g_signal_connect_data};
use jmap_backend_collection::deferred_delete::{
    PendingChild, Settled, clear_due, defer, delete_later, restore, retry, settle, watch,
};
use jmap_backend_collection::delete_resource::DeleteError;
use jmap_collection_sync::DeleteFailure;
use jmap_collection_sync::pending::{Due, Pending, UNDO_WINDOW, decide};

mod common;
use common::{with_timeout, with_timeout_duration};

static NEXT: AtomicU32 = AtomicU32::new(0);

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A plain `ESource` with a main context of its own, released on drop. The
/// thread that makes it is the main thread of the source.
struct Source(*mut ESource);

impl Source {
    fn new() -> Self {
        let uid = CString::new(unique("jmap-deferred")).expect("no NUL in the uid");
        let mut error = ptr::null_mut();
        // SAFETY: a NUL-terminated uid, a new main context and a GError
        // out-parameter. The source keeps its own reference to the context.
        let source = unsafe {
            let context = g_main_context_new();
            assert_ne!(g_main_context_acquire(context), GFALSE);
            let source = e_source_new_with_uid(uid.as_ptr(), context, &mut error);
            g_main_context_unref(context);
            source
        };
        assert!(!source.is_null(), "e_source_new_with_uid failed");
        Self(source)
    }

    fn enabled(&self) -> bool {
        // SAFETY: a live source.
        unsafe { e_source_get_enabled(self.0) != GFALSE }
    }

    fn due(&self) -> Option<Due> {
        // SAFETY: a live source.
        unsafe { jmap_config::pending_delete::read(self.0) }
    }

    fn refusal(&self) -> Option<String> {
        // SAFETY: a live source.
        unsafe { jmap_config::delete_refused::read(self.0) }
    }

    /// Handles all that waits on the main thread of the source.
    fn iterate(&self) {
        // SAFETY: a live source. This thread owns its context.
        unsafe {
            let context = e_source_ref_main_context(self.0);
            while g_main_context_iteration(context, GFALSE) != GFALSE {}
            g_main_context_unref(context);
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // A waiting callback refers to the source, and the source to its context.
        self.iterate();
        // SAFETY: this struct holds the only reference. The release is the pair
        // of the acquire in `new`.
        unsafe {
            let context = e_source_ref_main_context(self.0);
            g_object_unref(self.0.cast());
            g_main_context_release(context);
            g_main_context_unref(context);
        }
    }
}

#[test]
fn defer_disables_the_child_and_stores_the_due_time() {
    with_timeout(|| {
        let source = Source::new();
        let now = SystemTime::now();
        assert!(source.enabled());

        // SAFETY: a live source.
        let due = unsafe { defer(source.0, "bob@jmap.example.com:0", now) };

        assert_eq!(due, Due::after_window(now));
        assert_eq!(source.due(), Some(due));
        assert!(!source.enabled());
        // SAFETY: a live source.
        let login = unsafe { jmap_config::pending_delete_server::read(source.0) };
        assert_eq!(login.as_deref(), Some("bob@jmap.example.com:0"));
    });
}

/// What the fake does when `settle` asks it to destroy or remove.
#[derive(Clone, Copy)]
enum Outcome {
    Ok,
    Fail,
    /// The server gives no answer.
    Offline,
}

/// A child with its state in memory. It records each call that changes it.
struct Fake {
    uid: String,
    present: bool,
    enabled: Mutex<bool>,
    due: Mutex<Option<Due>>,
    destroy: Outcome,
    remove: Outcome,
    calls: Mutex<Vec<&'static str>>,
    /// The reason that `restore` got.
    reason: Mutex<String>,
    /// The number of reads of the due time, so a test knows that a check ran.
    due_reads: AtomicU32,
}

impl Fake {
    fn pending(due: Due) -> Self {
        Self {
            uid: unique("fake"),
            present: true,
            enabled: Mutex::new(false),
            due: Mutex::new(Some(due)),
            destroy: Outcome::Ok,
            remove: Outcome::Ok,
            calls: Mutex::new(Vec::new()),
            reason: Mutex::new(String::new()),
            due_reads: AtomicU32::new(0),
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }

    fn due_now(&self) -> Option<Due> {
        *self.due.lock().unwrap()
    }

    fn is_enabled(&self) -> bool {
        *self.enabled.lock().unwrap()
    }
}

impl PendingChild for Fake {
    fn uid(&self) -> String {
        self.uid.clone()
    }

    fn present(&self) -> bool {
        self.present
    }

    fn enabled(&self) -> bool {
        *self.enabled.lock().unwrap()
    }

    fn due(&self) -> Option<Due> {
        self.due_reads.fetch_add(1, Ordering::SeqCst);
        *self.due.lock().unwrap()
    }

    fn clear_due(&self) {
        self.calls.lock().unwrap().push("clear_due");
        *self.due.lock().unwrap() = None;
    }

    fn restore(&self, reason: &str) {
        self.calls.lock().unwrap().push("restore");
        *self.reason.lock().unwrap() = reason.to_owned();
        *self.enabled.lock().unwrap() = true;
        *self.due.lock().unwrap() = None;
    }

    fn destroy_on_server(&self) -> Result<(), DeleteError> {
        self.calls.lock().unwrap().push("destroy_on_server");
        match self.destroy {
            Outcome::Ok => Ok(()),
            Outcome::Fail => Err(DeleteError::Server(DeleteFailure::Client(
                jmap_client::Error::Protocol("refused".to_owned()),
            ))),
            Outcome::Offline => Err(DeleteError::Server(DeleteFailure::Client(
                jmap_client::Error::Unreachable("no route to host".to_owned()),
            ))),
        }
    }

    fn remove(&self) -> Result<(), String> {
        self.calls.lock().unwrap().push("remove");
        match self.remove {
            Outcome::Ok => Ok(()),
            Outcome::Fail | Outcome::Offline => Err("busy".to_owned()),
        }
    }
}

fn past() -> Due {
    Due::from_stamp(1).expect("a positive stamp")
}

#[test]
fn a_due_child_is_destroyed_on_the_server_and_then_removed() {
    let child = Fake::pending(past());

    assert_eq!(settle(&child, SystemTime::now()), Settled::Destroyed);
    assert_eq!(child.calls(), ["destroy_on_server", "remove"]);
}

#[test]
fn a_child_before_its_due_time_waits_and_nothing_goes_to_the_server() {
    let now = SystemTime::now();
    let child = Fake::pending(Due::after_window(now));

    assert_eq!(settle(&child, now), Settled::Wait(UNDO_WINDOW));
    assert!(child.calls().is_empty());
}

#[test]
fn an_enabled_child_is_undone_and_its_due_time_is_cleared() {
    let child = Fake::pending(past());
    *child.enabled.lock().unwrap() = true;

    assert_eq!(settle(&child, SystemTime::now()), Settled::Undone);
    assert_eq!(child.calls(), ["clear_due"]);
    assert_eq!(child.due_now(), None);
}

#[test]
fn a_child_without_a_due_time_is_not_changed() {
    let child = Fake::pending(past());
    *child.due.lock().unwrap() = None;

    assert_eq!(settle(&child, SystemTime::now()), Settled::NotPending);
    assert!(child.calls().is_empty());
}

#[test]
fn a_child_that_the_registry_no_longer_has_is_not_destroyed() {
    let child = Fake {
        present: false,
        ..Fake::pending(past())
    };

    assert_eq!(settle(&child, SystemTime::now()), Settled::Gone);
    assert!(child.calls().is_empty());
}

/// A collection that is still on the server must not stay hidden. The child
/// is enabled before the due time is cleared: a stop between the two leaves an
/// enabled child with a due time, which the next check undoes.
#[test]
fn a_refused_destroy_restores_the_child_and_removes_nothing() {
    let child = Fake {
        destroy: Outcome::Fail,
        ..Fake::pending(past())
    };

    assert_eq!(settle(&child, SystemTime::now()), Settled::Restored);
    assert_eq!(child.calls(), ["destroy_on_server", "restore"]);
    assert!(
        child.reason.lock().unwrap().contains("refused"),
        "the user gets no reason"
    );
    assert!(child.is_enabled());
    assert_eq!(child.due_now(), None);
}

/// The user deleted the collection, so it stays hidden until the server can
/// be reached.
#[test]
fn a_destroy_without_a_connection_keeps_the_delete_pending() {
    let child = Fake {
        destroy: Outcome::Offline,
        ..Fake::pending(past())
    };

    assert_eq!(settle(&child, SystemTime::now()), Settled::Kept);
    assert_eq!(child.calls(), ["destroy_on_server"]);
    assert!(!child.is_enabled());
    assert_eq!(child.due_now(), Some(past()));
}

/// The collection is gone from the server, so the child must not come back.
/// It stays hidden with no due time, and the next populate removes it as
/// obsolete.
#[test]
fn a_failed_removal_after_the_destroy_keeps_the_child_hidden() {
    let child = Fake {
        remove: Outcome::Fail,
        ..Fake::pending(past())
    };

    assert_eq!(settle(&child, SystemTime::now()), Settled::Stale);
    assert_eq!(child.calls(), ["destroy_on_server", "remove", "clear_due"]);
    assert!(!child.is_enabled());
}

#[test]
fn watch_waits_for_the_due_time_then_destroys() {
    with_timeout(|| {
        let start = Instant::now();
        let due = Due::after_window(SystemTime::now() + Duration::from_secs(1) - UNDO_WINDOW);
        let handle = watch(Fake::pending(due)).expect("a first watch of this child");

        assert_eq!(handle.join().expect("no panic"), Settled::Destroyed);
        assert!(start.elapsed() >= Duration::from_millis(900));
    });
}

#[test]
fn a_second_watch_of_the_same_child_is_refused_while_the_first_runs() {
    with_timeout_duration(Duration::from_secs(20), || {
        let due = Due::after_window(SystemTime::now() + Duration::from_secs(2) - UNDO_WINDOW);
        let first = Fake::pending(due);
        let uid = first.uid.clone();
        let handle = watch(first).expect("a first watch of this child");

        let second = Fake {
            uid: uid.clone(),
            ..Fake::pending(due)
        };
        assert!(watch(second).is_none());

        assert_eq!(handle.join().expect("no panic"), Settled::Destroyed);
        let third = Fake {
            uid,
            ..Fake::pending(past())
        };
        let handle = watch(third).expect("the first watch has ended");
        assert_eq!(handle.join().expect("no panic"), Settled::Destroyed);
    });
}

/// A child whose check panics. Its thread never gets to a server call.
struct PanicsOnCheck(String);

impl PendingChild for PanicsOnCheck {
    fn uid(&self) -> String {
        self.0.clone()
    }

    fn present(&self) -> bool {
        panic!("the check of this child fails");
    }

    fn enabled(&self) -> bool {
        unreachable!("present panics first")
    }

    fn due(&self) -> Option<Due> {
        unreachable!("present panics first")
    }

    fn clear_due(&self) {
        unreachable!("present panics first")
    }

    fn restore(&self, _reason: &str) {
        unreachable!("present panics first")
    }

    fn destroy_on_server(&self) -> Result<(), DeleteError> {
        unreachable!("present panics first")
    }

    fn remove(&self) -> Result<(), String> {
        unreachable!("present panics first")
    }
}

/// Without this, a child whose thread panics can never be watched again, and
/// its pending delete does not continue until the registry restarts.
#[test]
fn a_watch_thread_that_panics_lets_the_child_be_watched_again() {
    with_timeout(|| {
        let uid = unique("panics");
        let handle = watch(PanicsOnCheck(uid.clone())).expect("a first watch of this child");
        assert!(handle.join().is_err(), "the thread panics");

        let again = Fake {
            uid,
            ..Fake::pending(past())
        };
        let handle = watch(again).expect("the panicked watch has ended");
        assert_eq!(handle.join().expect("no panic"), Settled::Destroyed);
    });
}

/// The vfunc defers and starts the watch in one step, so a check of an older
/// watch cannot run between the two.
#[test]
fn delete_later_defers_the_source_and_watches_the_child() {
    with_timeout(|| {
        let source = Source::new();
        let now = SystemTime::now();
        let child = Fake::pending(Due::after_window(now));
        let uid = child.uid.clone();

        // SAFETY: a live source, and the fake stands for it.
        let due = unsafe { delete_later(source.0, "", child, now) };

        assert_eq!(due, Some(Due::after_window(now)));
        assert_eq!(source.due(), due);
        assert!(!source.enabled());
        let again = Fake {
            uid,
            ..Fake::pending(Due::after_window(now))
        };
        assert!(watch(again).is_none(), "the first thread still waits");
    });
}

/// The main thread of a registry, in short: EDS stores a changed source, and a
/// late idle callback sets the properties again from the stored text.
struct Registry {
    context: *mut GMainContext,
    source: *mut ESource,
    stored: Mutex<(bool, Option<Due>)>,
}

impl Registry {
    /// The first late callback waits already.
    fn new(source: &Source) -> Box<Self> {
        // SAFETY: a live source. This thread owns its context.
        let context = unsafe { e_source_ref_main_context(source.0) };
        // Earlier changes of the source must not store it a second time.
        source.iterate();
        let registry = Box::new(Self {
            context,
            source: source.0,
            stored: Mutex::new((source.enabled(), source.due())),
        });
        let data = ptr::from_ref(&*registry).cast_mut().cast();
        // SAFETY: the test drops the source, and with it the handler, before the
        // registry. The transmute only changes the arguments of a C callback.
        unsafe {
            g_signal_connect_data(
                source.0.cast(),
                c"changed".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(*mut ESource, gpointer),
                    unsafe extern "C" fn(),
                >(store)),
                data,
                None,
                0,
            );
            g_idle_add_in(context, read_again, data);
        }
        registry
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        // SAFETY: paired with `new`.
        unsafe { g_main_context_unref(self.context) };
    }
}

unsafe fn g_idle_add_in(
    context: *mut GMainContext,
    f: unsafe extern "C" fn(gpointer) -> gboolean,
    data: gpointer,
) {
    // SAFETY: a new source that the context owns after the unref.
    unsafe {
        let idle = glib_sys::g_idle_source_new();
        glib_sys::g_source_set_callback(idle, Some(f), data, None);
        glib_sys::g_source_attach(idle, context);
        glib_sys::g_source_unref(idle);
    }
}

unsafe extern "C" fn store(source: *mut ESource, data: gpointer) {
    // SAFETY: `data` is the registry of the test, and `source` is live.
    unsafe {
        let registry = &*data.cast::<Registry>();
        let now = state_of(source);
        if std::mem::replace(&mut *registry.stored.lock().unwrap(), now) != now {
            g_idle_add_in(registry.context, read_again, data);
        }
    }
}

unsafe extern "C" fn read_again(data: gpointer) -> gboolean {
    // SAFETY: as in `store`.
    unsafe {
        let registry = &*data.cast::<Registry>();
        let stored = *registry.stored.lock().unwrap();
        if state_of(registry.source) != stored {
            e_source_set_enabled(registry.source, stored.0.into());
            jmap_config::pending_delete::write(registry.source, stored.1);
        }
    }
    GFALSE
}

/// # Safety
///
/// `source` must be a live source.
unsafe fn state_of(source: *mut ESource) -> (bool, Option<Due>) {
    // SAFETY: the contract of this function.
    unsafe {
        (
            e_source_get_enabled(source) != GFALSE,
            jmap_config::pending_delete::read(source),
        )
    }
}

/// Runs `change` on a worker thread, as EDS runs the vfunc, while this thread is
/// the main thread of the registry. The worker gets a head start.
fn change_from_a_worker(source: &Source, change: impl FnOnce() + Send) {
    std::thread::scope(|scope| {
        let worker = scope.spawn(change);
        let start = Instant::now();
        while !worker.is_finished() {
            if start.elapsed() > Duration::from_millis(300) {
                source.iterate();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    source.iterate();
}

/// The vfunc runs on a worker thread. A late callback of EDS on the main thread
/// must not enable the source again, or the delete of the user is lost.
#[test]
fn a_delete_survives_a_late_read_of_the_stored_source() {
    with_timeout(|| {
        let source = Source::new();
        let _registry = Registry::new(&source);
        let now = SystemTime::now();
        let at = source.0 as usize;

        change_from_a_worker(&source, move || {
            let child = Fake::pending(Due::after_window(now));
            // SAFETY: a live source, and the fake stands for it.
            unsafe { delete_later(at as *mut ESource, "", child, now) };
        });

        assert!(!source.enabled(), "the source is shown again");
        assert_eq!(source.due(), Some(Due::after_window(now)));
        drop(source);
    });
}

/// The opposite direction: a refused delete must not leave the source hidden.
#[test]
fn a_restore_survives_a_late_read_of_the_stored_source() {
    with_timeout(|| {
        let source = Source::new();
        // SAFETY: a live source.
        unsafe { defer(source.0, "", SystemTime::now()) };
        let _registry = Registry::new(&source);
        let at = source.0 as usize;

        change_from_a_worker(&source, move || {
            // SAFETY: a live source.
            unsafe { restore(at as *mut ESource, "not permitted") };
        });

        assert!(source.enabled(), "the source stays hidden");
        assert_eq!(source.due(), None);
        assert_eq!(source.refusal().as_deref(), Some("not permitted"));

        // A new delete makes the old reason wrong.
        // SAFETY: a live source.
        unsafe { defer(source.0, "", SystemTime::now()) };
        assert_eq!(source.refusal(), None);
        drop(source);
    });
}

/// A due time that comes back after an Undo deletes the collection later, if the
/// source is disabled for a different reason.
#[test]
fn a_cleared_due_time_survives_a_late_read_of_the_stored_source() {
    with_timeout(|| {
        let source = Source::new();
        // SAFETY: a live source. The undo of the user enables it.
        unsafe {
            defer(source.0, "", SystemTime::now());
            e_source_set_enabled(source.0, GTRUE);
        }
        let _registry = Registry::new(&source);
        let at = source.0 as usize;

        change_from_a_worker(&source, move || {
            // SAFETY: a live source.
            unsafe { clear_due(at as *mut ESource) };
        });

        assert!(source.enabled());
        assert_eq!(source.due(), None, "the due time came back");
        drop(source);
    });
}

/// A new delete can come before the main thread clears the old due time.
#[test]
fn a_late_clear_keeps_the_due_time_of_a_new_delete() {
    with_timeout(|| {
        let source = Source::new();
        let start = SystemTime::now();
        // SAFETY: a live source. The undo of the user enables it.
        unsafe {
            defer(source.0, "", start);
            e_source_set_enabled(source.0, GTRUE);
        }
        let at = source.0 as usize;
        std::thread::spawn(move || {
            // SAFETY: a live source.
            unsafe { clear_due(at as *mut ESource) };
        })
        .join()
        .unwrap();

        // SAFETY: a live source.
        let due = unsafe { defer(source.0, "", start + Duration::from_secs(5)) };
        source.iterate();

        assert_eq!(source.due(), Some(due));
        assert!(!source.enabled());
        drop(source);
    });
}

/// A child whose due time moves one day later after the first check, as when
/// the wall clock moves back by one day during the wait.
struct ClockMovesBack {
    child: Fake,
    checks: AtomicU32,
}

impl PendingChild for ClockMovesBack {
    fn uid(&self) -> String {
        self.child.uid()
    }

    fn present(&self) -> bool {
        self.child.present()
    }

    fn enabled(&self) -> bool {
        self.child.enabled()
    }

    fn due(&self) -> Option<Due> {
        let due = self.child.due()?;
        if self.checks.fetch_add(1, Ordering::SeqCst) == 0 {
            return Some(due);
        }
        Due::from_stamp(due.stamp() + 86_400)
    }

    fn clear_due(&self) {
        self.child.clear_due();
    }

    fn restore(&self, reason: &str) {
        self.child.restore(reason);
    }

    fn destroy_on_server(&self) -> Result<(), DeleteError> {
        self.child.destroy_on_server()
    }

    fn remove(&self) -> Result<(), String> {
        self.child.remove()
    }
}

/// The info bar closes after at most one window. The destroy must not wait for
/// the wall clock to catch up with the stored due time.
#[test]
fn a_clock_that_moves_back_during_the_wait_does_not_extend_it() {
    with_timeout_duration(Duration::from_secs(20), || {
        let due = Due::after_window(SystemTime::now() + Duration::from_secs(1) - UNDO_WINDOW);
        let child = ClockMovesBack {
            child: Fake::pending(due),
            checks: AtomicU32::new(0),
        };
        let handle = watch(child).expect("a first watch of this child");

        assert_eq!(handle.join().expect("no panic"), Settled::Destroyed);
    });
}

/// A [`Fake`] that the test can change while a thread watches it.
struct Shared(Arc<Fake>);

impl PendingChild for Shared {
    fn uid(&self) -> String {
        self.0.uid()
    }

    fn present(&self) -> bool {
        self.0.present()
    }

    fn enabled(&self) -> bool {
        self.0.enabled()
    }

    fn due(&self) -> Option<Due> {
        self.0.due()
    }

    fn clear_due(&self) {
        self.0.clear_due();
    }

    fn restore(&self, reason: &str) {
        self.0.restore(reason);
    }

    fn destroy_on_server(&self) -> Result<(), DeleteError> {
        self.0.destroy_on_server()
    }

    fn remove(&self) -> Result<(), String> {
        self.0.remove()
    }
}

/// Delete, Undo and delete again while the first thread still sleeps. The second
/// delete gets its own full window, not the end of the first one.
#[test]
fn a_delete_again_after_undo_waits_for_its_own_due_time() {
    with_timeout_duration(Duration::from_secs(60), || {
        // A slow machine can start the thread after the first due time. Then the
        // first delete completes before the Undo, and the try proves nothing.
        for _ in 0..3 {
            if let Some(waited) = delete_undo_delete() {
                assert!(
                    waited >= Duration::from_secs(4),
                    "destroyed after {waited:?}, before the second due time"
                );
                return;
            }
        }
        panic!("in each try, the first due time was too near at the Undo");
    });
}

/// Deletes, undoes and deletes again inside the first window. Returns the time
/// from the second delete to the destroy. Returns `None` if less than one second
/// of the first window is left at the Undo.
fn delete_undo_delete() -> Option<Duration> {
    let source = Source::new();
    let first = SystemTime::now() + Duration::from_secs(2) - UNDO_WINDOW;
    let first_due = Due::after_window(first);
    let fake = Arc::new(Fake::pending(first_due));

    // SAFETY: a live source, and the fake stands for it.
    unsafe { delete_later(source.0, "", Shared(Arc::clone(&fake)), first) };
    // The thread checks once, then sleeps until the first due time.
    while fake.due_reads.load(Ordering::SeqCst) == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    *fake.enabled.lock().unwrap() = true;
    match decide(false, Some(first_due), SystemTime::now()) {
        Pending::Wait(left) if left >= Duration::from_secs(1) => {}
        _ => return None,
    }
    if !fake.calls().is_empty() {
        return None;
    }

    let start = Instant::now();
    let again = SystemTime::now() + Duration::from_secs(4) - UNDO_WINDOW;
    *fake.due.lock().unwrap() = Some(Due::after_window(again));
    *fake.enabled.lock().unwrap() = false;
    // SAFETY: as above.
    unsafe { delete_later(source.0, "", Shared(Arc::clone(&fake)), again) };

    while !fake.calls().contains(&"destroy_on_server") {
        std::thread::sleep(Duration::from_millis(20));
    }
    let waited = start.elapsed();
    assert_eq!(fake.calls(), ["destroy_on_server", "remove"]);
    Some(waited)
}

/// A child whose first destroy gets no answer. That destroy waits for `answer`.
struct SlowThenOnline {
    child: Arc<Fake>,
    tries: AtomicU32,
    answer: Mutex<mpsc::Receiver<()>>,
}

impl PendingChild for SlowThenOnline {
    fn uid(&self) -> String {
        self.child.uid()
    }

    fn present(&self) -> bool {
        self.child.present()
    }

    fn enabled(&self) -> bool {
        self.child.enabled()
    }

    fn due(&self) -> Option<Due> {
        self.child.due()
    }

    fn clear_due(&self) {
        self.child.clear_due();
    }

    fn restore(&self, reason: &str) {
        self.child.restore(reason);
    }

    fn destroy_on_server(&self) -> Result<(), DeleteError> {
        self.child.destroy_on_server()?;
        if self.tries.fetch_add(1, Ordering::SeqCst) > 0 {
            return Ok(());
        }
        self.answer.lock().unwrap().recv().expect("the answer");
        Err(DeleteError::from(jmap_client::Error::Transport(
            "connection reset".to_owned(),
        )))
    }

    fn remove(&self) -> Result<(), String> {
        self.child.remove()
    }
}

/// The login comes back while the first destroy still waits for its answer.
/// Nothing else tries again before the next login.
#[test]
fn a_retry_during_a_destroy_with_no_answer_sends_it_again() {
    with_timeout(|| {
        let fake = Arc::new(Fake::pending(past()));
        let (answer, receiver) = mpsc::channel();
        let handle = watch(SlowThenOnline {
            child: Arc::clone(&fake),
            tries: AtomicU32::new(0),
            answer: Mutex::new(receiver),
        })
        .expect("a first watch of this child");
        while fake.calls().is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }

        retry(Shared(Arc::clone(&fake)));
        assert_eq!(fake.calls(), ["destroy_on_server"], "one destroy at a time");
        answer.send(()).expect("the destroy waits");

        assert_eq!(handle.join().expect("no panic"), Settled::Destroyed);
        assert_eq!(
            fake.calls(),
            ["destroy_on_server", "destroy_on_server", "remove"]
        );
    });
}

/// A login in the undo window must not end the window.
#[test]
fn a_retry_before_the_due_time_does_nothing() {
    let fake = Arc::new(Fake::pending(Due::after_window(SystemTime::now())));

    retry(Shared(Arc::clone(&fake)));

    let handle = watch(PanicsOnCheck(fake.uid())).expect("the retry started no watch");
    assert!(handle.join().is_err());
    assert!(fake.calls().is_empty());
}
