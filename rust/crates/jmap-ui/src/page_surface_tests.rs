// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The same cases for each page of the account editor, through its surface.
//!
//! A test sees only what Evolution sees: the page that `create` returns, its
//! widget tree, and the shell. Thus a change to the internals of a page does
//! not change these tests. Each case runs for the Vacation, Delegates,
//! Sharing and Filters pages.
//!
//! A write is the action of the page that changes the server. The Vacation
//! page writes when the account editor saves. The other pages write when the
//! user clicks a button.

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eds_sys::ESource;
use evo_sys::{
    EMailConfigPage, GtkWidget, gtk_button_get_type, gtk_container_get_children,
    gtk_container_get_type, gtk_label_get_text, gtk_label_get_type, gtk_widget_destroy,
};
use gio_sys::{GAsyncReadyCallback, GAsyncResult, GCancellable};
use glib_sys::{
    G_LOG_FLAG_FATAL, G_LOG_FLAG_RECURSION, G_LOG_LEVEL_CRITICAL, G_SOURCE_CONTINUE,
    G_SOURCE_REMOVE, GError, GFALSE, GList, GLogLevelFlags, GTRUE, GType, g_clear_error,
    g_list_free, g_log_default_handler, g_log_remove_handler, g_log_set_handler,
    g_main_context_iteration, g_timeout_add, gboolean, gpointer,
};
use gobject_sys::{
    GObject, GTypeInstance, g_object_ref, g_object_ref_sink, g_object_unref,
    g_type_check_instance_is_a,
};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_client::{Activation, Client, Credentials};
use jmap_mock::{HostileScenario, MockServer, MockServerBuilder};
use jmap_proto::principals::Principal;

use crate::delegation::{
    AddressBookDelegationLevel, CalendarDelegationLevel, commit_address_book_delegation,
    commit_calendar_delegation,
};
use crate::link::connect_account_tests::{account_source, mock_port};
use crate::link::{ShellOffline, TestShell};
use crate::widget;

unsafe extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
    fn gtk_widget_is_sensitive(widget: *mut GtkWidget) -> gboolean;
    fn gtk_widget_get_visible(widget: *mut GtkWidget) -> gboolean;
    fn gtk_button_clicked(button: *mut GtkWidget);
    fn gtk_check_button_get_type() -> GType;
    fn gtk_toggle_button_get_active(button: *mut GtkWidget) -> gboolean;
    fn gtk_toggle_button_set_active(button: *mut GtkWidget, active: gboolean);
    fn gtk_tree_view_get_type() -> GType;
    fn gtk_tree_view_get_model(view: *mut GtkWidget) -> *mut GObject;
    fn gtk_tree_view_set_cursor(
        view: *mut GtkWidget,
        path: *mut c_void,
        column: *mut c_void,
        start_editing: gboolean,
    );
    fn gtk_tree_model_iter_n_children(model: *mut GObject, iter: *mut c_void) -> c_int;
    fn gtk_tree_path_new_first() -> *mut c_void;
    fn gtk_tree_path_free(path: *mut c_void);
    fn gtk_window_list_toplevels() -> *mut GList;
    fn gtk_dialog_get_type() -> GType;
    fn gtk_dialog_response(dialog: *mut GtkWidget, response: c_int);
    fn e_mail_config_page_submit(
        page: *mut EMailConfigPage,
        cancellable: *mut GCancellable,
        callback: GAsyncReadyCallback,
        user_data: gpointer,
    );
    fn e_mail_config_page_submit_finish(
        page: *mut EMailConfigPage,
        result: *mut GAsyncResult,
        error: *mut *mut GError,
    ) -> gboolean;
}

/// `GTK_RESPONSE_CANCEL`.
const RESPONSE_CANCEL: c_int = -6;

/// The longest time that a test waits for a worker answer.
const WAIT: Duration = Duration::from_secs(10);

/// The start of the offline note of each page.
const OFFLINE_NOTE: &str = "You are offline.";

/// One page of the account editor.
struct PageKind {
    /// Registers the page type.
    register: fn() -> GType,
    /// The public constructor of the page, as the notebook extension calls it.
    create: unsafe fn(*mut ESource) -> *mut EMailConfigPage,
    /// Gives a mock server that offers the feature of the page.
    server: fn(MockServerBuilder) -> MockServer,
    /// A capability of the load, or the prefix of its method names, for the
    /// failure knob of the mock.
    failing: &'static str,
    /// A method that the load of the page sends.
    load_method: &'static str,
    /// Puts the data on the server that gives a write of the page a target.
    seed: fn(&MockServer),
    /// Starts one write through the widgets of a loaded page.
    write: unsafe fn(&Page),
    /// The method that the write sends.
    write_method: &'static str,
    /// Starts a write and takes it back before it gets to the server.
    take_back: unsafe fn(&Page),
    /// Whether the page locks its own controls while a write runs. The
    /// account editor locks itself during its save, so the Vacation page
    /// does not.
    locks_while_writing: bool,
}

fn plain(builder: MockServerBuilder) -> MockServer {
    builder.start()
}

/// A client of the test, to put data on the server.
fn seed_client(server: &MockServer) -> Client {
    Client::connect(server.origin(), Credentials::none()).unwrap()
}

/// The principal that the seeded shares and delegations name.
fn seed_bob(server: &MockServer) -> jmap_proto::Id {
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&server.account_id()).unwrap();
    account.seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"))
}

fn no_seed(_server: &MockServer) {}

/// Bob is a delegate on the calendars of the account.
fn seed_delegate(server: &MockServer) {
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        account.seed_calendar("Work", false);
    }
    let bob = seed_bob(server);
    let client = seed_client(server);
    commit_calendar_delegation(
        &client,
        &server.account_id(),
        &bob,
        CalendarDelegationLevel::Editor,
    )
    .unwrap();
}

/// Bob has a share on each address book of the account.
fn seed_share(server: &MockServer) {
    let bob = seed_bob(server);
    let client = seed_client(server);
    commit_address_book_delegation(
        &client,
        &server.account_id(),
        &bob,
        AddressBookDelegationLevel::Reviewer,
    )
    .unwrap();
}

/// One active filter script.
fn seed_script(server: &MockServer) {
    seed_client(server)
        .sieve_script_put(
            &server.account_id(),
            None,
            "custom",
            "keep;\n",
            Activation::Activate,
        )
        .unwrap();
}

/// Vacation: the user turns the responder on, and the editor saves.
unsafe fn vacation_write(page: &Page) {
    page.toggle_check_button();
    page.submit();
}

/// Vacation: the user turns the responder on and off again, and the editor saves.
unsafe fn vacation_take_back(page: &Page) {
    page.toggle_check_button();
    page.toggle_check_button();
    page.submit();
}

unsafe fn delegates_write(page: &Page) {
    page.select_first_rows();
    page.click("Re_voke");
}

unsafe fn sharing_write(page: &Page) {
    page.select_first_rows();
    page.click("_Remove");
}

unsafe fn filters_write(page: &Page) {
    page.select_first_rows();
    page.click("Deact_ivate");
}

/// The user opens the Add dialog and cancels it.
unsafe fn cancel_add(page: &Page) {
    // SAFETY: a callback with no data, on the main loop that the dialog runs.
    unsafe { g_timeout_add(20, Some(cancel_dialogs), ptr::null_mut()) };
    page.click("_Add…");
}

/// Cancels each open dialog. Runs again until a dialog is open.
unsafe extern "C" fn cancel_dialogs(_data: gpointer) -> gboolean {
    let mut found = false;
    // SAFETY: the list and its windows are live on this thread. The list is
    // freed below; GTK owns the windows.
    unsafe {
        let list = gtk_window_list_toplevels();
        let mut node = list;
        while !node.is_null() {
            let window = (*node).data.cast::<GtkWidget>();
            if is_a(window.cast(), gtk_dialog_get_type()) {
                found = true;
                gtk_dialog_response(window, RESPONSE_CANCEL);
            }
            node = (*node).next;
        }
        g_list_free(list);
    }
    if found {
        G_SOURCE_REMOVE
    } else {
        G_SOURCE_CONTINUE
    }
}

fn with_one_book(builder: MockServerBuilder) -> MockServer {
    let server = builder.start();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        account.seed_address_book("Personal", false);
    }
    server
}

const VACATION: PageKind = PageKind {
    register: register_static::<crate::vacation::page::VacationPage>,
    create: crate::vacation::page::create,
    server: plain,
    failing: "VacationResponse/",
    load_method: "VacationResponse/get",
    seed: no_seed,
    write: vacation_write,
    write_method: "VacationResponse/set",
    take_back: vacation_take_back,
    locks_while_writing: false,
};

const DELEGATES: PageKind = PageKind {
    register: register_static::<crate::delegates::page::DelegatesPage>,
    create: crate::delegates::page::create,
    server: plain,
    failing: "Calendar/",
    load_method: "Calendar/get",
    seed: seed_delegate,
    write: delegates_write,
    write_method: "Calendar/set",
    take_back: cancel_add,
    locks_while_writing: true,
};

const SHARING: PageKind = PageKind {
    register: register_static::<crate::sharing::page::SharingPage>,
    create: crate::sharing::page::create,
    server: with_one_book,
    failing: "AddressBook/",
    load_method: "AddressBook/get",
    seed: seed_share,
    write: sharing_write,
    write_method: "AddressBook/set",
    take_back: cancel_add,
    locks_while_writing: true,
};

const FILTERS: PageKind = PageKind {
    register: register_static::<crate::filters::page::FiltersPage>,
    create: crate::filters::page::create,
    server: plain,
    failing: "urn:ietf:params:jmap:sieve",
    load_method: "SieveScript/get",
    seed: seed_script,
    write: filters_write,
    write_method: "SieveScript/set",
    take_back: cancel_add,
    locks_while_writing: true,
};

/// The result of a save of the account editor: `None` until it ends.
type Submitted = RefCell<Option<Result<(), String>>>;

/// A page as Evolution holds it, with one reference of the test.
struct Page(*mut GObject, Box<Submitted>);

/// A button the user can click now: shown, and not locked.
///
/// A hidden button with no page code of its own that ever shows it (for
/// example a `GtkInfoBar`'s own built-in close button, template-built and
/// left at its default sensitivity) stays sensitive while hidden. Checking
/// only sensitivity would count it as usable.
unsafe fn is_usable_button(w: *mut GtkWidget) -> bool {
    // SAFETY: w is a live widget, per the contract.
    unsafe {
        is_a(w.cast(), gtk_button_get_type())
            && gtk_widget_is_sensitive(w) != GFALSE
            && gtk_widget_get_visible(w) != GFALSE
    }
}

impl Page {
    /// Creates the page of `kind` for an account on `server`. The load starts.
    ///
    /// # Safety
    ///
    /// Call on the GTK test thread, after `gtk_init_check`.
    unsafe fn create(kind: &PageKind, server: &MockServer, uid: &str) -> Self {
        (kind.register)();
        let source = account_source(
            uid,
            Some("127.0.0.1"),
            mock_port(server),
            None,
            "plain/password",
        );
        // SAFETY: the source is live during the call, and the type is registered.
        unsafe {
            let page: *mut GObject = (kind.create)(source.as_ptr()).cast();
            assert!(!page.is_null(), "create gave no page");
            g_object_ref_sink(page.cast());
            Self(page, Box::default())
        }
    }

    /// Saves the page, as the account editor does on OK. [`Page::submitted`]
    /// gives the result when the save ends.
    fn submit(&self) {
        *self.1.borrow_mut() = None;
        let data: *const Submitted = &*self.1;
        // SAFETY: a live page. The box lives as long as the page, and the
        // test pumps the main loop until the callback ran.
        unsafe {
            e_mail_config_page_submit(
                self.0.cast(),
                ptr::null_mut(),
                Some(submit_done),
                data.cast_mut().cast(),
            );
        }
    }

    /// The result of the last [`Page::submit`], or `None` while it runs.
    fn submitted(&self) -> Option<Result<(), String>> {
        self.1.borrow().clone()
    }

    /// The live buttons with the label `label`.
    fn buttons(&self, label: &str) -> Vec<*mut GtkWidget> {
        self.widgets()
            .into_iter()
            // SAFETY: each widget is live.
            .filter(|&w| unsafe {
                is_a(w.cast(), gtk_button_get_type())
                    && read_string(evo_sys::gtk_button_get_label(w.cast())).as_deref()
                        == Some(label)
            })
            .collect()
    }

    /// Clicks the one button with the label `label`.
    fn click(&self, label: &str) {
        let buttons = self.buttons(label);
        assert_eq!(buttons.len(), 1, "no single {label:?} button");
        // SAFETY: a live button. The test gave the page time to make it usable.
        unsafe {
            assert!(
                gtk_widget_is_sensitive(buttons[0]) != GFALSE,
                "{label:?} is not usable; status: {:?}",
                self.status()
            );
            gtk_button_clicked(buttons[0]);
        }
    }

    /// Selects the first row of each list that has rows.
    fn select_first_rows(&self) {
        for view in self.widgets() {
            // SAFETY: each widget is live; the path is ours to free.
            unsafe {
                if !is_a(view.cast(), gtk_tree_view_get_type()) {
                    continue;
                }
                let model = gtk_tree_view_get_model(view);
                if model.is_null() || gtk_tree_model_iter_n_children(model, ptr::null_mut()) == 0 {
                    continue;
                }
                let path = gtk_tree_path_new_first();
                gtk_tree_view_set_cursor(view, path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);
            }
        }
    }

    /// Changes the state of the one check button of the page.
    fn toggle_check_button(&self) {
        let checks: Vec<_> = self
            .widgets()
            .into_iter()
            // SAFETY: each widget is live.
            .filter(|&w| unsafe { is_a(w.cast(), gtk_check_button_get_type()) })
            .collect();
        assert_eq!(checks.len(), 1, "the page has no single check button");
        // SAFETY: a live check button.
        unsafe {
            let active = gtk_toggle_button_get_active(checks[0]);
            gtk_toggle_button_set_active(checks[0], if active == GFALSE { GTRUE } else { GFALSE });
        }
    }

    /// Every widget under the page, the page not included.
    fn widgets(&self) -> Vec<*mut GtkWidget> {
        let mut found = Vec::new();
        let mut open = vec![self.0.cast::<GtkWidget>()];
        while let Some(parent) = open.pop() {
            // SAFETY: the page and its children are live; the list is ours to free.
            unsafe {
                if !is_a(parent.cast(), gtk_container_get_type()) {
                    continue;
                }
                let list = gtk_container_get_children(parent.cast());
                let mut item: *mut GList = list;
                while !item.is_null() {
                    let child = (*item).data.cast::<GtkWidget>();
                    found.push(child);
                    open.push(child);
                    item = (*item).next;
                }
                g_list_free(list);
            }
        }
        found
    }

    /// The text of the status label of the page.
    fn status(&self) -> String {
        // SAFETY: a live label.
        unsafe { read_string(gtk_label_get_text(self.status_label().cast())).unwrap_or_default() }
    }

    /// The status label of the page.
    fn status_label(&self) -> *mut GtkWidget {
        let labels: Vec<_> = self
            .widgets()
            .into_iter()
            // SAFETY: each widget is live.
            .filter(|&w| unsafe {
                is_a(w.cast(), gtk_label_get_type())
                    && widget::get_accessible_role(w.cast()) == evo_sys::ATK_ROLE_STATUSBAR
            })
            .collect();
        assert_eq!(labels.len(), 1, "the page has no single status label");
        labels[0]
    }

    /// The number of buttons that the user can click now.
    fn usable_buttons(&self) -> usize {
        self.widgets()
            .into_iter()
            // SAFETY: each widget is live.
            .filter(|&w| unsafe { is_usable_button(w) })
            .count()
    }

    /// The labels of the buttons that the user can click now.
    fn usable_button_labels(&self) -> Vec<String> {
        self.widgets()
            .into_iter()
            // SAFETY: each widget is live.
            .filter(|&w| unsafe { is_usable_button(w) })
            // SAFETY: a live button.
            .map(|w| unsafe {
                read_string(evo_sys::gtk_button_get_label(w.cast())).unwrap_or_default()
            })
            .collect()
    }

    /// Destroys the page, as the account editor does when it closes.
    fn destroy(&self) {
        // SAFETY: the page is live; the test keeps its own reference.
        unsafe { gtk_widget_destroy(self.0.cast()) };
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: the reference that `create` took.
        unsafe {
            gtk_widget_destroy(self.0.cast());
            g_object_unref(self.0.cast());
        }
    }
}

/// The callback of [`Page::submit`]. `data` is the [`Submitted`] of the page.
unsafe extern "C" fn submit_done(source: *mut GObject, result: *mut GAsyncResult, data: gpointer) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the page and the result that GIO gave to this callback.
    let ok = unsafe { e_mail_config_page_submit_finish(source.cast(), result, &mut error) };
    let outcome = if ok != GFALSE {
        Ok(())
    } else {
        // SAFETY: a failed finish sets the error. It is ours to free.
        unsafe {
            let message = if error.is_null() {
                String::new()
            } else {
                read_string((*error).message).unwrap_or_default()
            };
            g_clear_error(&mut error);
            Err(message)
        }
    };
    // SAFETY: the data that `Page::submit` gave; the page still holds it.
    unsafe { *(*data.cast::<Submitted>()).borrow_mut() = Some(outcome) };
}

/// Whether `object` is an instance of `gtype`.
///
/// # Safety
///
/// `object` must be a live GObject.
unsafe fn is_a(object: *mut GObject, gtype: GType) -> bool {
    // SAFETY: the contract of this function.
    unsafe { g_type_check_instance_is_a(object.cast::<GTypeInstance>(), gtype) != GFALSE }
}

/// Runs the main loop until `done` is true. Gives false after [`WAIT`].
fn pump_until(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + WAIT;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        // SAFETY: the default context, which the GTK test thread owns.
        unsafe { g_main_context_iteration(ptr::null_mut(), GFALSE) };
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

/// Runs the main loop for `time`.
fn pump_for(time: Duration) {
    let deadline = Instant::now() + time;
    let _ = pump_until(|| Instant::now() >= deadline);
}

/// The number of CRITICAL messages of the watched log domains.
static CRITICALS: AtomicUsize = AtomicUsize::new(0);

/// The log domains of GTK, GObject and the Evolution widgets. Only the GTK
/// test thread writes to them, so other tests do not add to the count.
const WATCHED_DOMAINS: [&CStr; 4] = [c"Gtk", c"GLib-GObject", c"GLib", c"evolution-util"];

unsafe extern "C" fn count_critical(
    domain: *const c_char,
    level: GLogLevelFlags,
    message: *const c_char,
    data: gpointer,
) {
    CRITICALS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: the arguments that GLib gave to this handler.
    unsafe { g_log_default_handler(domain, level, message, data) };
}

/// Counts the CRITICAL messages of [`WATCHED_DOMAINS`] until the drop.
struct CriticalWatch {
    handlers: Vec<(&'static CStr, c_uint)>,
    before: usize,
}

impl CriticalWatch {
    fn start() -> Self {
        let handlers = WATCHED_DOMAINS
            .iter()
            .map(|&domain| {
                // SAFETY: a static domain name and a handler with no data.
                let id = unsafe {
                    g_log_set_handler(
                        domain.as_ptr(),
                        G_LOG_LEVEL_CRITICAL | G_LOG_FLAG_FATAL | G_LOG_FLAG_RECURSION,
                        Some(count_critical),
                        ptr::null_mut(),
                    )
                };
                (domain, id)
            })
            .collect();
        Self {
            handlers,
            before: CRITICALS.load(Ordering::SeqCst),
        }
    }

    fn count(&self) -> usize {
        CRITICALS.load(Ordering::SeqCst) - self.before
    }
}

impl Drop for CriticalWatch {
    fn drop(&mut self) {
        for (domain, id) in &self.handlers {
            // SAFETY: a handler that `start` installed for this domain.
            unsafe { g_log_remove_handler(domain.as_ptr(), *id) };
        }
    }
}

/// Runs `body` on the GTK test thread. Skips with no display. Fails when GTK
/// logs a CRITICAL message during the body, for example for a freed widget.
fn on_gtk(body: impl FnOnce() + Send + 'static) {
    crate::gtk_test_main::run(|| {
        // SAFETY: no arguments. GTK stays on this thread for the whole test.
        if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
            eprintln!("skipped: no display for GTK");
            return;
        }
        let watch = CriticalWatch::start();
        body();
        assert_eq!(watch.count(), 0, "GTK logged CRITICAL messages");
    });
}

/// Load: online, the page loads and the user can use it.
fn loads_online(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let server = (kind.server)(MockServer::builder());
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let page = unsafe { Page::create(kind, &server, uid) };
        assert!(
            pump_until(|| page.usable_buttons() > 0),
            "no control became usable after the load; status: {:?}",
            page.status()
        );
        assert!(
            !page.status().starts_with(OFFLINE_NOTE),
            "an online page says offline"
        );
    });
}

/// Offline: a page opened offline says so, sends nothing, and loads when the
/// shell goes online.
fn opened_offline_loads_when_online(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let server = (kind.server)(MockServer::builder());
        let shell = TestShell::install(true);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let page = unsafe { Page::create(kind, &server, uid) };
        assert!(
            pump_until(|| page.status().starts_with(OFFLINE_NOTE)),
            "no offline note on a page opened offline; status: {:?}",
            page.status()
        );
        assert_eq!(page.usable_buttons(), 0, "a control is usable offline");

        // SAFETY: on the main loop of the test.
        unsafe { shell.set_offline(false) };
        assert!(
            pump_until(|| page.usable_buttons() > 0),
            "the page did not load when the shell went online; status: {:?}",
            page.status()
        );
        assert!(
            !page.status().starts_with(OFFLINE_NOTE),
            "the offline note stayed after the load"
        );
    });
}

/// Offline: the load did not run because the shell was offline. The shell
/// is online again when the answer comes, with no signal. The page loads.
fn offline_answer_after_the_shell_came_back_loads(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let server = (kind.server)(MockServer::builder());
        let _shell = TestShell::install(true);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let page = unsafe { Page::create(kind, &server, uid) };
        // No `notify::online`: only the answer of the load sees the change.
        let _online = ShellOffline::set(false);
        assert!(
            pump_until(|| page.usable_buttons() > 0),
            "the page did not load again; status: {:?}",
            page.status()
        );
        assert!(
            !page.status().starts_with(OFFLINE_NOTE),
            "the offline note stayed after the load"
        );
    });
}

/// Offline: a loaded page locks when the shell goes offline, and unlocks
/// when it comes back.
fn locks_offline_and_unlocks_online(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let server = (kind.server)(MockServer::builder());
        let shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let page = unsafe { Page::create(kind, &server, uid) };
        assert!(pump_until(|| page.usable_buttons() > 0), "no load");
        let usable = page.usable_buttons();

        // SAFETY: on the main loop of the test.
        unsafe { shell.set_offline(true) };
        assert_eq!(page.usable_buttons(), 0, "a control is usable offline");
        assert!(
            page.status().starts_with(OFFLINE_NOTE),
            "no offline note; status: {:?}",
            page.status()
        );

        // SAFETY: as above.
        unsafe { shell.set_offline(false) };
        assert!(
            pump_until(|| page.usable_buttons() == usable),
            "the controls did not come back online: {} of {usable}",
            page.usable_buttons()
        );
        assert!(
            !page.status().starts_with(OFFLINE_NOTE),
            "the offline note stayed online"
        );
    });
}

/// Offline: the shell goes offline while the load runs. The page locks when
/// the answer comes.
fn load_that_ends_offline_locks(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let server = (kind.server)(MockServer::builder());
        let hold = server.hold_next_method(kind.load_method);
        let shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let page = unsafe { Page::create(kind, &server, uid) };
        hold.wait_until_held(WAIT);
        // SAFETY: on the main loop of the test.
        unsafe { shell.set_offline(true) };
        hold.release();
        assert!(
            pump_until(|| page.status().starts_with(OFFLINE_NOTE)),
            "no offline note after the load; status: {:?}",
            page.status()
        );
        pump_for(Duration::from_millis(200));
        assert_eq!(page.usable_buttons(), 0, "a control is usable offline");
    });
}

/// Error: a load that the server fails shows a message and leaves the page
/// locked.
fn failed_load_says_so(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let server = (kind.server)(MockServer::builder().failing_capability(kind.failing));
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let page = unsafe { Page::create(kind, &server, uid) };
        assert!(
            pump_until(|| !page.status().is_empty()),
            "a failed load shows no message"
        );
        pump_for(Duration::from_millis(200));
        assert!(
            page.status().contains("could not be read"),
            "a failed load does not say so; status: {:?}",
            page.status()
        );
        assert_eq!(
            page.usable_buttons(),
            0,
            "a control is usable after a failed load: {:?}; status: {:?}",
            page.usable_button_labels(),
            page.status()
        );
    });
}

/// Destroyed mid-call: the editor closes while the load runs. The answer
/// comes after the destroy and changes nothing.
fn destroyed_during_the_load(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let server = (kind.server)(MockServer::builder());
        let hold = server.hold_next_method(kind.load_method);
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let page = unsafe { Page::create(kind, &server, uid) };
        hold.wait_until_held(WAIT);
        page.destroy();
        hold.release();
        pump_for(Duration::from_millis(500));
        assert!(
            page.widgets().is_empty(),
            "the answer after the destroy added widgets to the page"
        );
    });
}

/// Whether the server got a call of `method` after the first `before` calls.
fn sent_after(server: &MockServer, before: usize, method: &str) -> bool {
    server
        .method_calls()
        .iter()
        .skip(before)
        .any(|m| m == method)
}

/// The `/set` calls that got to the server after the first `before` calls.
fn writes_after(server: &MockServer, before: usize) -> Vec<String> {
    server
        .method_calls()
        .into_iter()
        .skip(before)
        .filter(|m| m.ends_with("/set"))
        .collect()
}

/// Starts a server with the seed of `kind`, and a page that is loaded and
/// usable on it.
///
/// # Safety
///
/// Call on the GTK test thread, after `gtk_init_check`.
unsafe fn loaded_page(
    kind: &'static PageKind,
    uid: &str,
    server: MockServerBuilder,
) -> (MockServer, Page) {
    let server = (kind.server)(server);
    (kind.seed)(&server);
    // SAFETY: the contract of this function.
    let page = unsafe { Page::create(kind, &server, uid) };
    assert!(
        pump_until(|| page.usable_buttons() > 0),
        "no load; status: {:?}",
        page.status()
    );
    (server, page)
}

/// Whether the write that the test started on `page` ended. `before` is the
/// number of calls before the write.
fn write_ended(kind: &PageKind, server: &MockServer, before: usize, page: &Page) -> bool {
    if kind.locks_while_writing {
        sent_after(server, before, kind.write_method) && page.usable_buttons() > 0
    } else {
        page.submitted().is_some()
    }
}

/// Save: the account editor saves a page with no change. The page sends no
/// write, and the save succeeds.
fn save_with_no_change_writes_nothing(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let (server, page) = unsafe { loaded_page(kind, uid, MockServer::builder()) };
        let before = server.method_calls().len();
        page.submit();
        assert!(
            pump_until(|| page.submitted().is_some()),
            "the save did not end"
        );
        assert_eq!(
            page.submitted(),
            Some(Ok(())),
            "a save with no change failed"
        );
        pump_for(Duration::from_millis(200));
        assert_eq!(
            writes_after(&server, before),
            Vec::<String>::new(),
            "a save with no change wrote"
        );
    });
}

/// Save: a write gets to the server, and the page is usable after it.
fn write_gets_to_the_server(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let (server, page) = unsafe { loaded_page(kind, uid, MockServer::builder()) };
        let before = server.method_calls().len();
        // SAFETY: a loaded page on the GTK test thread.
        unsafe { (kind.write)(&page) };
        assert!(
            pump_until(|| write_ended(kind, &server, before, &page)),
            "the write did not end; calls: {:?}; status: {:?}",
            server.method_calls(),
            page.status()
        );
        assert!(
            sent_after(&server, before, kind.write_method),
            "no {} call: {:?}",
            kind.write_method,
            server.method_calls()
        );
        assert!(
            !matches!(page.submitted(), Some(Err(_))),
            "the save failed: {:?}",
            page.submitted()
        );
        assert!(
            !page.status().contains("could not"),
            "the page shows a failure: {:?}",
            page.status()
        );
        assert!(
            page.usable_buttons() > 0,
            "the page is not usable after the write"
        );
    });
}

/// Busy: while a write waits for the server, the user cannot start a
/// second one. The page is usable again when the answer comes.
fn write_in_flight_locks_the_page(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let (server, page) = unsafe { loaded_page(kind, uid, MockServer::builder()) };
        let hold = server.hold_next_method(kind.write_method);
        let before = server.method_calls().len();
        // SAFETY: a loaded page on the GTK test thread.
        unsafe { (kind.write)(&page) };
        // The change of the user can change the controls (Vacation dates).
        let usable = page.usable_buttons();
        hold.wait_until_held(WAIT);
        pump_for(Duration::from_millis(100));
        if kind.locks_while_writing {
            assert_eq!(
                page.usable_buttons(),
                0,
                "a control is usable during the write: {:?}",
                page.usable_button_labels()
            );
        } else {
            assert_eq!(
                page.usable_buttons(),
                usable,
                "the page changed its controls during the save of the editor"
            );
            assert_eq!(page.submitted(), None, "the save ended before its answer");
        }
        hold.release();
        assert!(
            pump_until(|| write_ended(kind, &server, before, &page)),
            "the page stayed busy after the answer; status: {:?}",
            page.status()
        );
    });
}

/// Error: the server fails the write. The user sees why, and the page is
/// usable again.
fn failed_write_says_so(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let (server, page) = unsafe { loaded_page(kind, uid, MockServer::builder()) };
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state.failing_capability = Some(kind.write_method.to_owned());
            state
                .hostile_scenarios
                .insert(HostileScenario::FailingAdvertisedCapability);
        }
        let before = server.method_calls().len();
        // SAFETY: a loaded page on the GTK test thread.
        unsafe { (kind.write)(&page) };
        assert!(
            pump_until(|| write_ended(kind, &server, before, &page)),
            "the failed write did not end; status: {:?}",
            page.status()
        );
        pump_for(Duration::from_millis(200));
        let reported = match page.submitted() {
            Some(Err(message)) => !message.is_empty(),
            _ => page.status().contains("could not"),
        };
        assert!(
            reported,
            "the failure is not shown; save: {:?}; status: {:?}",
            page.submitted(),
            page.status()
        );
        assert!(
            page.usable_buttons() > 0,
            "the page stayed locked after a failed write"
        );
    });
}

/// Cancel: the user takes a write back before it gets to the server. The
/// page sends nothing and stays usable.
fn taken_back_write_sends_nothing(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let (server, page) = unsafe { loaded_page(kind, uid, MockServer::builder()) };
        let usable = page.usable_buttons();
        let status = page.status();
        let before = server.method_calls().len();
        // SAFETY: a loaded page on the GTK test thread.
        unsafe { (kind.take_back)(&page) };
        if !kind.locks_while_writing {
            assert!(
                pump_until(|| page.submitted().is_some()),
                "the save did not end"
            );
            assert_eq!(page.submitted(), Some(Ok(())));
        }
        pump_for(Duration::from_millis(300));
        assert_eq!(
            writes_after(&server, before),
            Vec::<String>::new(),
            "a write that the user took back got to the server"
        );
        assert_eq!(page.usable_buttons(), usable, "the controls changed");
        assert_eq!(page.status(), status, "the status changed");
    });
}

/// Destroyed mid-call: the editor closes while a write waits for the
/// server. The answer comes after the destroy and changes nothing.
fn destroyed_during_a_write(kind: &'static PageKind, uid: &'static str) {
    on_gtk(move || {
        let _shell = TestShell::install(false);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let (server, page) = unsafe { loaded_page(kind, uid, MockServer::builder()) };
        let hold = server.hold_next_method(kind.write_method);
        // SAFETY: a loaded page on the GTK test thread.
        unsafe { (kind.write)(&page) };
        hold.wait_until_held(WAIT);
        pump_for(Duration::from_millis(100));
        // The test keeps the label alive, to see what the answer does to it.
        let label = page.status_label();
        // SAFETY: a live label; the reference is released below.
        unsafe { g_object_ref(label.cast()) };
        let status = page.status();
        page.destroy();
        hold.release();
        if !kind.locks_while_writing {
            assert!(
                pump_until(|| page.submitted().is_some()),
                "the save did not end after the destroy"
            );
        }
        pump_for(Duration::from_millis(500));
        assert!(
            page.widgets().is_empty(),
            "the answer after the destroy added widgets to the page"
        );
        // SAFETY: the label is destroyed but the reference of the test keeps it.
        let after = unsafe { read_string(gtk_label_get_text(label.cast())).unwrap_or_default() };
        // SAFETY: the reference taken above.
        unsafe { g_object_unref(label.cast()) };
        eprintln!("DBG status={status:?} after={after:?}");
        assert_eq!(
            after, status,
            "the answer after the destroy changed the status"
        );
    });
}

/// Makes one test for each page from one case.
macro_rules! for_each_page {
    ($case:ident) => {
        mod $case {
            #[test]
            fn vacation() {
                super::$case(
                    &super::VACATION,
                    concat!("token:surface-vacation-", stringify!($case)),
                );
            }
            #[test]
            fn delegates() {
                super::$case(
                    &super::DELEGATES,
                    concat!("token:surface-delegates-", stringify!($case)),
                );
            }
            #[test]
            fn sharing() {
                super::$case(
                    &super::SHARING,
                    concat!("token:surface-sharing-", stringify!($case)),
                );
            }
            #[test]
            fn filters() {
                super::$case(
                    &super::FILTERS,
                    concat!("token:surface-filters-", stringify!($case)),
                );
            }
        }
    };
}

for_each_page!(loads_online);
for_each_page!(opened_offline_loads_when_online);
for_each_page!(offline_answer_after_the_shell_came_back_loads);
for_each_page!(locks_offline_and_unlocks_online);
for_each_page!(load_that_ends_offline_locks);
for_each_page!(failed_load_says_so);
for_each_page!(destroyed_during_the_load);
for_each_page!(save_with_no_change_writes_nothing);
for_each_page!(write_gets_to_the_server);
for_each_page!(write_in_flight_locks_the_page);
for_each_page!(failed_write_says_so);
for_each_page!(taken_back_write_sends_nothing);
for_each_page!(destroyed_during_a_write);
