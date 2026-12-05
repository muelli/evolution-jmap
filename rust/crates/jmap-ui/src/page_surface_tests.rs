// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The same cases for each page of the account editor, through its surface.
//!
//! A test sees only what Evolution sees: the page that `create` returns, its
//! widget tree, and the shell. Thus a change to the internals of a page does
//! not change these tests. Each case runs for the Vacation, Delegates,
//! Sharing and Filters pages.

use std::ffi::{CStr, c_char, c_int, c_uint};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eds_sys::ESource;
use evo_sys::{
    EMailConfigPage, GtkWidget, gtk_button_get_type, gtk_container_get_children,
    gtk_container_get_type, gtk_label_get_text, gtk_label_get_type, gtk_widget_destroy,
};
use glib_sys::{
    G_LOG_FLAG_FATAL, G_LOG_FLAG_RECURSION, G_LOG_LEVEL_CRITICAL, GFALSE, GList, GLogLevelFlags,
    GType, g_list_free, g_log_default_handler, g_log_remove_handler, g_log_set_handler,
    g_main_context_iteration, gpointer,
};
use gobject_sys::{
    GObject, GTypeInstance, g_object_ref_sink, g_object_unref, g_type_check_instance_is_a,
};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_mock::{MockServer, MockServerBuilder};

use crate::link::TestShell;
use crate::link::connect_account_tests::{account_source, mock_port};
use crate::widget;

unsafe extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> glib_sys::gboolean;
    fn gtk_widget_is_sensitive(widget: *mut GtkWidget) -> glib_sys::gboolean;
}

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
}

fn plain(builder: MockServerBuilder) -> MockServer {
    builder.start()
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
};

const DELEGATES: PageKind = PageKind {
    register: register_static::<crate::delegates::page::DelegatesPage>,
    create: crate::delegates::page::create,
    server: plain,
    failing: "Calendar/",
    load_method: "Calendar/get",
};

const SHARING: PageKind = PageKind {
    register: register_static::<crate::sharing::page::SharingPage>,
    create: crate::sharing::page::create,
    server: with_one_book,
    failing: "AddressBook/",
    load_method: "AddressBook/get",
};

const FILTERS: PageKind = PageKind {
    register: register_static::<crate::filters::page::FiltersPage>,
    create: crate::filters::page::create,
    server: plain,
    failing: "urn:ietf:params:jmap:sieve",
    load_method: "SieveScript/get",
};

/// A page as Evolution holds it, with one reference of the test.
struct Page(*mut GObject);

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
            Self(page)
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
        // SAFETY: a live label.
        unsafe { read_string(gtk_label_get_text(labels[0].cast())).unwrap_or_default() }
    }

    /// The number of buttons that the user can click now.
    fn usable_buttons(&self) -> usize {
        self.widgets()
            .into_iter()
            // SAFETY: each widget is live.
            .filter(|&w| unsafe {
                is_a(w.cast(), gtk_button_get_type()) && gtk_widget_is_sensitive(w) != GFALSE
            })
            .count()
    }

    /// The labels of the buttons that the user can click now.
    fn usable_button_labels(&self) -> Vec<String> {
        self.widgets()
            .into_iter()
            // SAFETY: each widget is live.
            .filter(|&w| unsafe {
                is_a(w.cast(), gtk_button_get_type()) && gtk_widget_is_sensitive(w) != GFALSE
            })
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
for_each_page!(locks_offline_and_unlocks_online);
for_each_page!(load_that_ends_offline_locks);
for_each_page!(failed_load_says_so);
for_each_page!(destroyed_during_the_load);
