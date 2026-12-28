// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The one thread that runs every GTK test of this crate.
//!
//! GTK is not thread-safe, and the default test harness gives every test its
//! own thread. Two problems follow, and this module closes both.
//!
//! First, two tests that build or destroy a GTK object at the same time can
//! corrupt process-wide GTK state. CTest hides this for the installed suite
//! with `--test-threads=1` (`cmake/Rust.cmake`); a plain `cargo test -p
//! jmap-ui` does not.
//!
//! Second, and worse, [`crate::dispatch::spawn_for`] sends a worker thread's
//! answer to the global default `GMainContext`. GLib runs an invoked
//! function on the calling thread when no thread owns that context. In
//! Evolution the GTK main loop owns it, so an answer always waits in a queue
//! and runs after the current main-loop callback. Under `cargo test` nothing
//! owns it, so a worker thread runs the answer itself, on its own thread, at
//! any time: during the destruction of the page it reports to, or during the
//! next test.
//!
//! The thread here supplies what the shell supplies. It takes the global
//! default context one time and keeps it for the life of the process, then
//! iterates it forever. [`run`] gives it a test body through that same
//! context and waits for the answer. Thus each test body and each worker
//! answer runs on this one thread, in the order the context queues them,
//! which is the order Evolution gives them.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ffi::c_char;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};

use glib_sys::{
    G_LOG_LEVEL_CRITICAL, G_LOG_LEVEL_WARNING, G_SOURCE_REMOVE, GFALSE, GList, GLogLevelFlags,
    GTRUE, g_idle_add, g_list_free, g_log_default_handler, g_log_set_default_handler,
    g_main_context_acquire, g_main_context_iteration, gboolean, gpointer,
};
use gobject_sys::{GObject, g_object_set_data_full, g_type_check_instance_is_a, g_type_from_name};
use jmap_tracing_capture::capture;

/// The test thread, started one time.
static GTK_THREAD: OnceLock<()> = OnceLock::new();

/// One test body at a time. A body can run a nested main loop of its own
/// (`gtk_dialog_run` does), and that loop dispatches the same context. Thus,
/// without this, a second body would start inside the first one.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Eight megabytes, the stack the test harness gives a test thread. A GTK
/// test body must not get less because it moved to this thread.
const STACK_SIZE: usize = 8 * 1024 * 1024;

/// Starts the GTK thread, and waits until it owns the global main context.
fn start() {
    GTK_THREAD.get_or_init(|| {
        let (ready, wait) = mpsc::channel();
        std::thread::Builder::new()
            .name("jmap-ui-gtk-tests".to_owned())
            .stack_size(STACK_SIZE)
            .spawn(move || {
                // SAFETY: NULL is the global main context. This thread keeps
                // it until the process ends, so no other thread can take it.
                let taken = unsafe { g_main_context_acquire(ptr::null_mut()) };
                assert_ne!(taken, GFALSE, "another thread owns the main context");
                ready.send(()).expect("the starter waits for this");
                loop {
                    // SAFETY: this thread owns the context. The iteration
                    // blocks until a source, a test body included, is ready.
                    unsafe { g_main_context_iteration(ptr::null_mut(), GTRUE) };
                }
            })
            .expect("the GTK test thread must start");
        wait.recv().expect("the GTK test thread must report ready");
    });
}

/// Runs `body` on the GTK thread and waits for it.
///
/// A panic in `body`, which is what a failed assertion is, travels back to
/// the calling test thread as a panic with the same message. Thus the test
/// harness still reports the failure, and reports what failed. The message
/// travels, not the payload: the test harness reads the printed output of
/// the thread it started, so a panic that stays on the GTK thread prints
/// nowhere the harness looks.
pub(crate) fn run<F>(body: F)
where
    F: FnOnce() + Send + 'static,
{
    start();
    // A poisoned lock means an earlier body panicked. That body is over, so
    // the next one still gets its turn.
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (done, wait) = mpsc::channel();
    crate::dispatch::on_main(move || {
        let outcome = catch_unwind(AssertUnwindSafe(body));
        done.send(outcome).expect("the caller waits for this");
    });
    match wait.recv() {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => panic!("{}", message_of(&panic)),
        Err(_) => panic!("the GTK test thread lost the test body"),
    }
}

/// `submit_finish` of a page.
type SubmitFinish = unsafe extern "C" fn(
    *mut evo_sys::EMailConfigPage,
    *mut gio_sys::GAsyncResult,
    *mut *mut glib_sys::GError,
) -> glib_sys::gboolean;

/// What [`submit`] waits for: the error text, or `None` for a save.
struct SubmitAnswer {
    finish: SubmitFinish,
    text: std::cell::RefCell<Option<Option<String>>>,
}

/// Submits `page` as the account editor does, and waits for the answer.
/// Returns the error text, or `None` when the save worked.
///
/// # Safety
///
/// `page` must be a live page with this `submit` and `finish`. Call from a test body of [`run`].
pub(crate) unsafe fn submit(
    submit: unsafe extern "C" fn(
        *mut evo_sys::EMailConfigPage,
        *mut gio_sys::GCancellable,
        gio_sys::GAsyncReadyCallback,
        gpointer,
    ),
    finish: SubmitFinish,
    page: *mut gobject_sys::GObject,
) -> Option<String> {
    unsafe extern "C" fn record(
        page: *mut gobject_sys::GObject,
        result: *mut gio_sys::GAsyncResult,
        answer: gpointer,
    ) {
        let answer = answer.cast::<SubmitAnswer>();
        let mut error = ptr::null_mut();
        // SAFETY: `result` is the task of the submit, and `answer` outlives the pump.
        unsafe {
            ((*answer).finish)(page.cast(), result, &mut error);
            let text = (!error.is_null()).then(|| {
                let text = std::ffi::CStr::from_ptr((*error).message);
                text.to_string_lossy().into_owned()
            });
            if !error.is_null() {
                glib_sys::g_error_free(error);
            }
            (*answer).text.replace(Some(text));
        }
    }
    let answer = SubmitAnswer {
        finish,
        text: std::cell::RefCell::new(None),
    };
    // SAFETY: the page is live, per the contract. `answer` outlives the pump.
    unsafe {
        submit(
            page.cast(),
            ptr::null_mut(),
            Some(record),
            ptr::from_ref(&answer).cast_mut().cast(),
        );
    }
    pump_until(|| answer.text.borrow().is_some());
    answer.text.into_inner().expect("the submit gave no answer")
}

/// Iterates the main context until `done`, at most ten seconds. Returns
/// `false` at the time limit. Call from a test body of [`run`].
pub(crate) fn pump_until(done: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done() {
        if std::time::Instant::now() > deadline {
            return false;
        }
        // SAFETY: the GTK test thread owns the global main context.
        unsafe { g_main_context_iteration(ptr::null_mut(), GFALSE) };
        std::thread::yield_now();
    }
    true
}

/// Counts the GLib warnings and criticals that `body` logs on this thread.
/// GTK logs a critical for a call on a freed widget. Messages of other
/// threads, for example a worker of an earlier test, go to the GLib default
/// handler. Call from a test body of [`run`].
pub(crate) fn criticals_from(body: impl FnOnce()) -> usize {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
    }

    unsafe extern "C" fn count_one(
        domain: *const c_char,
        level: GLogLevelFlags,
        message: *const c_char,
        _data: gpointer,
    ) {
        if !COUNTING.with(Cell::get) {
            // SAFETY: GLib passes the same arguments that its handler takes.
            unsafe { g_log_default_handler(domain, level, message, ptr::null_mut()) };
        } else if level & (G_LOG_LEVEL_CRITICAL | G_LOG_LEVEL_WARNING) != 0 {
            COUNT.fetch_add(1, Ordering::SeqCst);
        }
    }

    COUNT.store(0, Ordering::SeqCst);
    COUNTING.with(|counting| counting.set(true));
    // SAFETY: the handler only counts or forwards. The previous handler goes
    // back after the body.
    unsafe {
        let previous = g_log_set_default_handler(Some(count_one), ptr::null_mut());
        body();
        g_log_set_default_handler(previous, ptr::null_mut());
    }
    COUNTING.with(|counting| counting.set(false));
    COUNT.load(Ordering::SeqCst)
}

unsafe extern "C" {
    fn gtk_window_list_toplevels() -> *mut GList;
}

/// An idle callback that destroys every toplevel `GtkDialog`. Queue it with
/// `g_idle_add` before a `gtk_dialog_run`: it then runs in the nested loop.
///
/// # Safety
///
/// GLib calls this on the GTK test thread.
pub(crate) unsafe extern "C" fn destroy_dialogs(_data: gpointer) -> gboolean {
    // SAFETY: each toplevel in the list is live. The list is freed below.
    unsafe {
        let dialog_type = g_type_from_name(c"GtkDialog".as_ptr());
        let list = gtk_window_list_toplevels();
        let mut node = list;
        while !node.is_null() {
            let window = (*node).data;
            if g_type_check_instance_is_a(window.cast(), dialog_type) != GFALSE {
                evo_sys::gtk_widget_destroy(window.cast());
            }
            node = (*node).next;
        }
        g_list_free(list);
    }
    G_SOURCE_REMOVE
}

/// What [`close_editor_during_dialog`] gives for a correct action: the action keeps
/// the page alive to its end, and then makes no write and no call on a freed widget.
pub(crate) const PAGE_KEPT_AND_NO_WRITE: [&str; 4] = [
    "window destroyed",
    "dialog answered",
    "page finalized",
    "action returned",
];

/// The callback of an idle source.
type Idle = unsafe extern "C" fn(gpointer) -> gboolean;

thread_local! {
    static EDITOR_EVENTS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static EDITOR_ANSWER: Cell<Option<Idle>> = const { Cell::new(None) };
}

fn note(event: &'static str) {
    EDITOR_EVENTS.with_borrow_mut(|events| events.push(event));
}

/// Destroys `window` while the dialog of `act` runs, then calls `answer`. The shell
/// does the same to the account editor on quit. Returns the events in order.
///
/// # Safety
///
/// `window` must own the only reference to `page`. Call from a test body of [`run`].
/// `act` must open one dialog, and `answer` must close it.
pub(crate) unsafe fn close_editor_during_dialog(
    window: *mut evo_sys::GtkWidget,
    page: *mut GObject,
    act: impl FnOnce(),
    answer: Idle,
) -> Vec<&'static str> {
    unsafe extern "C" fn finalized(_data: gpointer) {
        note("page finalized");
    }

    unsafe extern "C" fn close(window: gpointer) -> gboolean {
        // SAFETY: the window is live until this call destroys it.
        unsafe { evo_sys::gtk_widget_destroy(window.cast()) };
        note("window destroyed");
        G_SOURCE_REMOVE
    }

    unsafe extern "C" fn answer_dialog(data: gpointer) -> gboolean {
        note("dialog answered");
        let answer = EDITOR_ANSWER.take().expect("one answer for each dialog");
        // SAFETY: this idle runs in the nested loop of the dialog, as `answer` needs.
        unsafe { answer(data) }
    }

    EDITOR_EVENTS.take();
    EDITOR_ANSWER.set(Some(answer));
    // SAFETY: the window and the page are live, per the contract. GObject frees
    // qdata in finalize, and a NULL value would remove the key. The two idles
    // run in the nested loop of the dialog, in this order.
    unsafe {
        g_object_set_data_full(page, c"probe".as_ptr(), page.cast(), Some(finalized));
        g_idle_add(Some(close), window.cast());
        g_idle_add(Some(answer_dialog), ptr::null_mut());
    }
    let (criticals, captured) = capture(|| criticals_from(act));
    if criticals != 0 {
        note("call on a freed widget");
    }
    let is_start =
        |(_, name, value): &(_, String, String)| name == "message" && value.ends_with(" started");
    if captured.iter().any(is_start) {
        note("write started");
    }
    note("action returned");
    EDITOR_EVENTS.take()
}

/// The message of a panic payload, as `panic!` and `assert!` make it.
fn message_of(panic: &Box<dyn Any + Send>) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        return (*text).to_owned();
    }
    if let Some(text) = panic.downcast_ref::<String>() {
        return text.clone();
    }
    "the GTK test body panicked with no message".to_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use glib_sys::g_main_context_is_owner;

    use super::*;

    /// The body runs somewhere else, and always on the same thread.
    #[test]
    fn every_body_runs_on_the_one_gtk_thread() {
        static SEEN: Mutex<Vec<thread::ThreadId>> = Mutex::new(Vec::new());

        let here = thread::current().id();
        for _ in 0..3 {
            run(|| SEEN.lock().unwrap().push(thread::current().id()));
        }
        let seen = SEEN.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|id| *id == seen[0]));
        assert_ne!(seen[0], here, "the body stayed on the calling thread");
    }

    /// The body owns the global main context, as a shell callback does.
    #[test]
    fn the_body_owns_the_global_main_context() {
        run(|| {
            // SAFETY: NULL is the global main context.
            assert_ne!(unsafe { g_main_context_is_owner(ptr::null_mut()) }, GFALSE);
        });
    }

    /// A critical from another thread, for example a worker of an earlier
    /// test, is not counted. A critical from the counting thread is.
    #[test]
    fn criticals_from_counts_only_the_calling_thread() {
        run(|| {
            let counted = criticals_from(|| {
                thread::spawn(|| {
                    // SAFETY: a static domain and a format with no arguments.
                    unsafe {
                        glib_sys::g_log(
                            c"jmap-ui-test".as_ptr(),
                            G_LOG_LEVEL_CRITICAL,
                            c"from another thread".as_ptr(),
                        );
                    }
                })
                .join()
                .unwrap();
                // SAFETY: as above.
                unsafe {
                    glib_sys::g_log(
                        c"jmap-ui-test".as_ptr(),
                        G_LOG_LEVEL_WARNING,
                        c"from the counting thread".as_ptr(),
                    );
                }
            });
            assert_eq!(counted, 1, "count only the critical of the counting thread");
        });
    }

    /// A failed assertion in the body still fails the test.
    #[test]
    fn a_panic_in_the_body_reaches_the_caller() {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let outcome = catch_unwind(|| {
            run(|| {
                COUNT.fetch_add(1, Ordering::SeqCst);
                panic!("from the body");
            })
        });
        assert!(outcome.is_err(), "the panic did not reach the caller");
        assert_eq!(COUNT.load(Ordering::SeqCst), 1);
    }
}
