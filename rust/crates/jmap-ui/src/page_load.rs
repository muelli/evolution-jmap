// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The load of a settings page, and how it follows the shell state.
//!
//! Each settings page connects to the server and loads its data on a worker
//! thread. The shell can go offline or online before the load starts, while
//! it runs, and after it ends. This module holds the part that all pages
//! share:
//!
//! - [`spawn_load`] starts the load, or answers [`LoadOutcome::Offline`]
//!   without a network call when the shell is offline.
//! - [`settle`] reads the shell state again when the answer arrives.
//! - [`LoadWait`] keeps the account source and tells the page what to do for
//!   a change of the shell state.
//! - [`LoadedPage`] and its functions ([`create`], [`apply_outcome`],
//!   [`apply_offline_change`], [`connect_shell`]) do the full cycle for a
//!   page: make it, load it, show the answer and follow the shell.

use std::cell::RefCell;
use std::ffi::CStr;
use std::ptr;

use eds_sys::ESource;
use evo_sys::EMailConfigPage;
use gio_sys::{
    GAsyncReadyCallback, GAsyncResult, GCancellable, GTask, g_task_new, g_task_propagate_boolean,
    g_task_return_boolean,
};
use glib_sys::{GFALSE, GTRUE, gpointer};
use gobject_sys::{
    G_CONNECT_DEFAULT, GObject, g_object_ref, g_object_unref, g_signal_connect_object,
    g_type_from_name,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::i18n::{translate, translate_with};
use jmap_backend_core::trampoline::{guard, log_critical};

use crate::dispatch;
use crate::link::{self, AccountLink, LoadOutcome, SendSource};
use crate::status_bar::{StatusBar, StatusKind};

/// What a page does with the answer of its load.
pub(crate) enum Settled<T> {
    /// The server answered. The page must read the shell state after it
    /// fills its widgets, because the shell can be offline now.
    Loaded(T),
    /// The shell is offline. Show the offline note and call
    /// [`LoadWait::wait`].
    Offline,
    /// The load did not run because the shell was offline, and the shell is
    /// online now. Start the load again.
    Retry,
    /// The load failed while the shell was online.
    Failed(String),
}

/// What a page does for a change of the shell state.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ShellChange {
    /// Nothing changes for this page.
    Ignore,
    /// The page waited for the shell. Start the load again.
    Reload,
    /// The page has its data. Lock or unlock its widgets.
    Apply,
}

/// The load data that a page keeps in its state.
#[derive(Default)]
pub(crate) struct LoadWait {
    /// The account source, kept so that the page can load again.
    source: Option<SendSource>,
    /// True while the page shows the offline note because its load did not
    /// run or failed offline. The next online change starts the load again.
    waits_for_online: bool,
}

impl LoadWait {
    /// Keeps the account source of the page.
    pub(crate) fn set_source(&mut self, source: SendSource) {
        self.source = Some(source);
    }

    /// A new reference to the account source, for a worker thread.
    pub(crate) fn source(&self) -> Option<SendSource> {
        self.source.as_ref().map(SendSource::another_ref)
    }

    /// Makes the next online change start the load again.
    pub(crate) fn wait(&mut self) {
        self.waits_for_online = true;
    }

    /// Decides what a change of the shell state to `offline` does.
    ///
    /// `has_link` is true after a load gave the page its data.
    /// `page_offline` is the lock state of such a page; this function
    /// updates it for [`ShellChange::Apply`].
    pub(crate) fn shell_change(
        &mut self,
        has_link: bool,
        page_offline: &mut bool,
        offline: bool,
    ) -> ShellChange {
        if !has_link {
            if offline || !self.waits_for_online {
                return ShellChange::Ignore;
            }
            self.waits_for_online = false;
            return ShellChange::Reload;
        }
        if *page_offline == offline {
            return ShellChange::Ignore;
        }
        *page_offline = offline;
        ShellChange::Apply
    }
}

/// Reads the shell state for the answer of a load.
///
/// A load that failed while the shell is offline is an offline load: the
/// page shows its offline note, not a transport error.
///
/// # Safety
///
/// Call on the main loop.
pub(crate) unsafe fn settle<T>(outcome: LoadOutcome<T>) -> Settled<T> {
    // SAFETY: this function runs on the main loop, per its contract.
    let offline = unsafe { link::shell_is_offline() };
    match outcome {
        LoadOutcome::Loaded(loaded) => Settled::Loaded(loaded),
        LoadOutcome::Offline | LoadOutcome::Failed(_) if offline => Settled::Offline,
        LoadOutcome::Offline => Settled::Retry,
        LoadOutcome::Failed(message) => Settled::Failed(message),
    }
}

/// Connects the account of `source` and runs `load` on a worker thread, then
/// gives the outcome to `finish` on the main loop if `page` is still alive.
/// If the shell is offline, the outcome is [`LoadOutcome::Offline`] and no
/// network call runs.
///
/// # Safety
///
/// `page` must be a live `GObject`. Call on the main loop.
pub(crate) unsafe fn spawn_load<T, L, F>(page: *mut GObject, source: SendSource, load: L, finish: F)
where
    T: Send + 'static,
    L: FnOnce(AccountLink) -> Result<T, String> + Send + 'static,
    F: FnOnce(*mut GObject, LoadOutcome<T>) + Send + 'static,
{
    // SAFETY: this function runs on the main loop, per its contract.
    let offline = unsafe { link::shell_is_offline() };
    let work = move || {
        if offline {
            return LoadOutcome::Offline;
        }
        // SAFETY: `source` keeps the source alive for all of this closure.
        match unsafe { link::connect_account(source.as_ptr()) }.and_then(load) {
            Ok(loaded) => LoadOutcome::Loaded(loaded),
            Err(message) => LoadOutcome::Failed(message),
        }
    };
    // SAFETY: `page` is live, per the contract of this function.
    unsafe { dispatch::spawn_for(page, work, finish) };
}

/// A settings page of the account editor whose load and shell state the
/// functions of this module control.
///
/// The page keeps its state in a `RefCell` in its object data. The functions
/// of this module never hold a borrow of it across a call of a hook.
pub(crate) trait LoadedPage: 'static {
    /// The state of the page.
    type State: 'static;
    /// What the worker thread loads from the server.
    type Loaded: Send + 'static;
    /// What the page reads on the main loop before the load, for the answer.
    type Context: Send + 'static;

    /// The registered type name of the page.
    const NAME: &'static CStr;
    /// The name of the page in the trace log.
    const LOG_NAME: &'static str;
    /// The note when the server does not offer the feature of the page.
    const NOT_OFFERED: &'static CStr;
    /// The note when the shell is offline.
    const OFFLINE: &'static CStr;
    /// The note when the load fails, with the message as `%1$s`.
    const LOAD_FAILED: &'static CStr;

    /// The state of `page`, or `None` before `instance_init`.
    ///
    /// # Safety
    ///
    /// `page` must be a live page of this type.
    unsafe fn state<'a>(page: *mut GObject) -> Option<&'a RefCell<Self::State>>;

    /// The load data in the state.
    fn load_wait(ui: &mut Self::State) -> &mut LoadWait;

    /// Decides what a change of the shell state to `offline` does, with
    /// [`LoadWait::shell_change`].
    fn shell_change(ui: &mut Self::State, offline: bool) -> ShellChange;

    /// The status bar of the page.
    fn status(ui: &Self::State) -> StatusBar;

    /// Reads the data for the answer from the account source.
    ///
    /// # Safety
    ///
    /// Call on the main loop.
    unsafe fn context(source: &SendSource) -> Self::Context;

    /// Loads the data of the page. This runs on a worker thread.
    fn load(link: AccountLink) -> Result<Self::Loaded, String>;

    /// Fills the widgets with `loaded`. Returns false, with no change, when
    /// the server does not offer the feature of the page.
    ///
    /// # Safety
    ///
    /// `cell` is the state of the live `page`, on the main loop. No borrow of
    /// it is held.
    unsafe fn fill(
        page: *mut GObject,
        cell: &RefCell<Self::State>,
        loaded: Self::Loaded,
        context: &Self::Context,
    ) -> bool;

    /// Shows an offline load. The page waits for the shell already.
    ///
    /// # Safety
    ///
    /// As [`LoadedPage::fill`].
    unsafe fn show_offline_load(cell: &RefCell<Self::State>, _context: &Self::Context) {
        let status = Self::status(&cell.borrow());
        // SAFETY: the bar is a live child of the page, per the contract.
        unsafe { status.set(&translate(Self::OFFLINE), StatusKind::Warning) };
    }

    /// Locks the widgets of a loaded page when `offline`, or unlocks them.
    ///
    /// # Safety
    ///
    /// As [`LoadedPage::fill`].
    unsafe fn show_offline(cell: &RefCell<Self::State>, offline: bool);
}

/// Makes the page `P` for the account of `connect_source` and starts its
/// load. Returns NULL if the type or the instance is missing.
///
/// A missing type means that [`crate::module::load`] did not run. The
/// function logs this, because a missing page looks the same as a refused
/// gate.
///
/// # Safety
///
/// `connect_source` must be a valid `ESource`. Call on the main loop. The
/// page keeps a reference to the source.
pub(crate) unsafe fn create<P: LoadedPage>(connect_source: *mut ESource) -> *mut EMailConfigPage {
    // SAFETY: NAME is a 'static NUL-terminated string.
    let gtype = unsafe { g_type_from_name(P::NAME.as_ptr()) };
    if gtype == 0 {
        log_critical(&format!(
            "{}: not registered; was the module loaded?",
            P::NAME.to_string_lossy()
        ));
        return ptr::null_mut();
    }
    // SAFETY: the widget type is registered. The new GtkWidget is floating,
    // and the container of e_mail_config_notebook_add_page sinks it.
    let page = unsafe {
        gobject_sys::g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null())
    };
    if page.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the source is valid, per the contract of this function. The
    // page owns the reference and releases it.
    let page_source = unsafe { SendSource::adopt(g_object_ref(connect_source.cast()).cast()) };
    // SAFETY: `page` is the live new instance of `P`.
    if let Some(cell) = unsafe { P::state(page) } {
        P::load_wait(&mut cell.borrow_mut()).set_source(page_source);
    }
    // SAFETY: `page` is the live new instance, and this runs on the main loop.
    unsafe { start_load::<P>(page) };
    page.cast()
}

/// Starts the load of the page from its source. If the shell is offline, the
/// answer is [`LoadOutcome::Offline`] and no network call runs.
///
/// # Safety
///
/// `page` must be a live page of `P`. Call on the main loop.
pub(crate) unsafe fn start_load<P: LoadedPage>(page: *mut GObject) {
    // SAFETY: the page is live, per the contract of this function.
    let Some(cell) = (unsafe { P::state(page) }) else {
        return;
    };
    let Some(source) = P::load_wait(&mut cell.borrow_mut()).source() else {
        return;
    };
    // SAFETY: this runs on the main loop, per the contract.
    let context = unsafe { P::context(&source) };
    let finish = move |page: *mut GObject, outcome| {
        // SAFETY: `with_strong` gives the live page, on the main loop.
        unsafe { apply_outcome::<P>(page, outcome, &context) };
    };
    // SAFETY: `page` is live, and this runs on the main loop, per the contract.
    unsafe { spawn_load(page, source, P::load, finish) };
}

/// Fills the page with the answer of its load, or shows why the load failed.
///
/// # Safety
///
/// `page` must be the live page of the load. Call on the main loop.
pub(crate) unsafe fn apply_outcome<P: LoadedPage>(
    page: *mut GObject,
    outcome: LoadOutcome<P::Loaded>,
    context: &P::Context,
) {
    // SAFETY: the page is live, per the contract.
    let Some(cell) = (unsafe { P::state(page) }) else {
        return;
    };
    let status = || P::status(&cell.borrow());
    // SAFETY: the answer arrives on the main loop. The page is live, and no
    // borrow of `cell` is held during the calls of the hooks.
    unsafe {
        match settle(outcome) {
            Settled::Loaded(loaded) => {
                if P::fill(page, cell, loaded, context) {
                    // The shell can go offline during the load. Its handler
                    // finds no link then, so read the state again.
                    apply_offline_change::<P>(page, link::shell_is_offline());
                } else {
                    status().set(&translate(P::NOT_OFFERED), StatusKind::Info);
                }
            }
            Settled::Retry => start_load::<P>(page),
            Settled::Offline => {
                P::load_wait(&mut cell.borrow_mut()).wait();
                P::show_offline_load(cell, context);
            }
            Settled::Failed(message) => {
                let text = translate_with(P::LOAD_FAILED, &[&message]);
                status().set(&text, StatusKind::BlockingError);
            }
        }
    }
}

/// Follows a change of the shell state to `offline`: a waiting page loads
/// again, and a loaded page locks or unlocks its widgets.
///
/// # Safety
///
/// `page` must be a live page of `P`. Call on the main loop.
pub(crate) unsafe fn apply_offline_change<P: LoadedPage>(page: *mut GObject, offline: bool) {
    // SAFETY: the page is live, per the contract of this function.
    let Some(cell) = (unsafe { P::state(page) }) else {
        return;
    };
    let change = P::shell_change(&mut cell.borrow_mut(), offline);
    match change {
        ShellChange::Ignore => {}
        // SAFETY: the page is live, and this runs on the main loop.
        ShellChange::Reload => unsafe { start_load::<P>(page) },
        ShellChange::Apply => {
            tracing::trace!(page = P::LOG_NAME, offline, "page offline state changed");
            // SAFETY: the page is live, and no borrow of `cell` is held.
            unsafe { P::show_offline(cell, offline) };
        }
    }
}

/// Connects the page to `notify::online` and `notify::network-available` of
/// the shell, so that an open page goes read-only at once. The dispose of the
/// page removes both connections.
///
/// # Safety
///
/// `page` must be a live page of `P`, and `shell` NULL or a live shell. Call
/// on the main loop.
pub(crate) unsafe fn connect_shell<P: LoadedPage>(page: *mut GObject, shell: *mut GObject) {
    if shell.is_null() {
        return;
    }
    for signal in [c"notify::online", c"notify::network-available"] {
        // SAFETY: both objects are live, per the contract. The connection
        // ends when either object is disposed.
        unsafe {
            g_signal_connect_object(
                shell.cast(),
                signal.as_ptr(),
                gcallback(
                    on_shell_online_changed::<P>
                        as unsafe extern "C" fn(*mut GObject, gpointer, gpointer),
                ),
                page.cast(),
                G_CONNECT_DEFAULT,
            )
        };
    }
}

/// The handler of `notify::online` and `notify::network-available` on the
/// shell. Each signal makes it read [`link::shell_is_offline`] again and
/// apply a change.
///
/// # Safety
///
/// The GLib signal system calls this with the page as the data pointer.
pub(crate) unsafe extern "C" fn on_shell_online_changed<P: LoadedPage>(
    _shell: *mut GObject,
    _pspec: gpointer,
    page: gpointer,
) {
    guard("page_load::shell-notify", (), || {
        // SAFETY: this handler runs on the main loop, the same thread that
        // writes the shell's `online` and `network-available` properties.
        // The page is live: its dispose removes this connection, and the
        // emission holds a reference to the page.
        unsafe { apply_offline_change::<P>(page.cast(), link::shell_is_offline()) };
    });
}

/// `EMailConfigPage.submit` of a page that writes each change at once. The
/// save button of the account editor has nothing to write then.
///
/// # Safety
///
/// The interface vtable calls this with a live page. `cancellable` is NULL
/// or valid. `callback` and `user_data` are the usual GIO pair.
pub(crate) unsafe extern "C" fn submit_nothing(
    page: *mut EMailConfigPage,
    cancellable: *mut GCancellable,
    callback: GAsyncReadyCallback,
    user_data: gpointer,
) {
    guard("page_load::submit_nothing", (), || {
        // SAFETY: the page is live, per the vfunc contract. This completes
        // the new task and releases the local reference.
        unsafe {
            let task = g_task_new(page.cast(), cancellable, callback, user_data);
            g_task_return_boolean(task, GTRUE);
            g_object_unref(task.cast());
        }
    });
}

/// `EMailConfigPage.submit_finish` for [`submit_nothing`].
///
/// # Safety
///
/// The interface vtable calls this. `result` is the `GTask` of
/// [`submit_nothing`]. `error` is NULL or writable.
pub(crate) unsafe extern "C" fn submit_nothing_finish(
    _page: *mut EMailConfigPage,
    result: *mut GAsyncResult,
    error: *mut *mut glib_sys::GError,
) -> glib_sys::gboolean {
    guard("page_load::submit_nothing_finish", GFALSE, || {
        // SAFETY: `result` is the task of submit. The GIO contract gives
        // finish the same result that the callback received.
        unsafe { g_task_propagate_boolean(result.cast::<GTask>(), error) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::ShellOffline;

    /// The page keeps its account source for each later load. Each call
    /// gives a new reference to the same source and keeps the source.
    #[test]
    fn the_kept_source_comes_back_for_each_load() {
        let mut wait = LoadWait::default();
        assert!(wait.source().is_none(), "a new page has no source");
        // SAFETY: no file and no main context. The source owns no other object.
        let raw =
            unsafe { eds_sys::e_source_new(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
        assert!(!raw.is_null(), "no test source");
        // SAFETY: a live source, and this call's only reference to it.
        wait.set_source(unsafe { SendSource::adopt(raw) });
        for load in 1..=2 {
            let source = wait.source().expect("the page keeps its source");
            assert_eq!(source.as_ptr(), raw, "load {load} got another source");
        }
    }

    fn settled(outcome: LoadOutcome<u8>, shell_offline: bool) -> Settled<u8> {
        let _shell = ShellOffline::set(shell_offline);
        // SAFETY: a test has no shell; the answer comes from `ShellOffline`.
        unsafe { settle(outcome) }
    }

    #[test]
    fn a_load_that_did_not_run_waits_while_the_shell_is_offline() {
        assert!(matches!(
            settled(LoadOutcome::Offline, true),
            Settled::Offline
        ));
    }

    /// The shell went online between the start of the load and its answer.
    /// No later online change comes, so the page must start the load now.
    #[test]
    fn a_load_that_did_not_run_starts_again_when_the_shell_is_online() {
        assert!(matches!(
            settled(LoadOutcome::Offline, false),
            Settled::Retry
        ));
    }

    #[test]
    fn a_load_that_fails_while_the_shell_is_offline_is_an_offline_load() {
        let outcome = LoadOutcome::Failed("no route to host".to_owned());
        assert!(matches!(settled(outcome, true), Settled::Offline));
    }

    #[test]
    fn a_load_that_fails_while_the_shell_is_online_keeps_its_message() {
        let outcome = LoadOutcome::Failed("no route to host".to_owned());
        match settled(outcome, false) {
            Settled::Failed(message) => assert_eq!(message, "no route to host"),
            _ => panic!("a failed load online must show its message"),
        }
    }

    #[test]
    fn a_loaded_answer_stays_loaded_while_the_shell_is_offline() {
        assert!(matches!(
            settled(LoadOutcome::Loaded(7), true),
            Settled::Loaded(7)
        ));
    }

    #[test]
    fn a_page_that_waits_reloads_one_time_when_the_shell_goes_online() {
        let mut load = LoadWait::default();
        let mut page_offline = false;
        load.wait();
        assert_eq!(
            load.shell_change(false, &mut page_offline, true),
            ShellChange::Ignore,
            "a second offline change must not start a load"
        );
        assert_eq!(
            load.shell_change(false, &mut page_offline, false),
            ShellChange::Reload
        );
        assert_eq!(
            load.shell_change(false, &mut page_offline, false),
            ShellChange::Ignore,
            "one load is in flight; a second online change must not start one more"
        );
        assert!(!page_offline, "a page with no link has no lock state");
    }

    /// A page with no link for a different cause (a load that failed online,
    /// or a server that does not offer the feature) keeps its message.
    #[test]
    fn a_page_that_does_not_wait_ignores_the_shell() {
        let mut load = LoadWait::default();
        let mut page_offline = false;
        for offline in [true, false] {
            assert_eq!(
                load.shell_change(false, &mut page_offline, offline),
                ShellChange::Ignore
            );
        }
    }

    #[test]
    fn a_loaded_page_applies_each_real_change_one_time() {
        let mut load = LoadWait::default();
        let mut page_offline = false;
        assert_eq!(
            load.shell_change(true, &mut page_offline, false),
            ShellChange::Ignore
        );
        assert_eq!(
            load.shell_change(true, &mut page_offline, true),
            ShellChange::Apply
        );
        assert!(page_offline);
        assert_eq!(
            load.shell_change(true, &mut page_offline, true),
            ShellChange::Ignore
        );
        assert_eq!(
            load.shell_change(true, &mut page_offline, false),
            ShellChange::Apply
        );
        assert!(!page_offline);
    }
}
