// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The vfuncs of the account setup backend, on a real *Receiving Email* page.
//
// `tests/backend.rs` tests the helpers of each vfunc over plain sources. These
// tests let Evolution make the backend: an `EMailConfigReceivingPage` loads it
// as an extension, as in the account assistant. Then each test calls a vfunc
// through the class struct and reads the page, the widgets and the sources.
//
// The page needs a source registry, but reads none during these tests. Thus
// the registry is a plain `ESourceRegistry` object with no D-Bus connection.
//
// The tests need a display (for example broadway). With no display, each test
// prints "skipped" and passes.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::Mutex;

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_MAIL_ACCOUNT, E_SOURCE_EXTENSION_OFFLINE,
    ESource, e_source_get_extension, e_source_get_uid, e_source_new,
    e_source_offline_get_stay_synchronized, e_source_offline_set_stay_synchronized,
    e_source_registry_get_type,
};
use evo_sys::{
    E_CONFIG_LOOKUP_RESULT_COLLECTION, EConfigLookup, EMailConfigServiceBackend,
    EMailConfigServiceBackendClass, e_config_lookup_add_result,
    e_config_lookup_result_simple_add_string, e_config_lookup_result_simple_new,
    e_mail_config_service_backend_get_collection, e_mail_config_service_backend_set_source,
};
use glib_sys::{
    G_LOG_LEVEL_CRITICAL, G_LOG_LEVEL_WARNING, GFALSE, GTRUE, GType, g_log_set_always_fatal,
    gboolean, gpointer,
};
use gobject_sys::{
    GObject, GTypeInstance, g_object_new, g_object_ref_sink, g_object_unref, g_signal_connect_data,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_config::account::{Account, read};
use jmap_config::backend::JmapConfigServiceBackend;
use jmap_tracing_capture::{capture, has};
use tracing::Level;

unsafe extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
    fn gtk_box_new(orientation: u32, spacing: c_int) -> *mut c_void;
    fn gtk_container_get_children(container: *mut c_void) -> *mut glib_sys::GList;
    fn gtk_grid_get_child_at(grid: *mut c_void, left: c_int, top: c_int) -> *mut c_void;
    fn gtk_entry_set_text(entry: *mut c_void, text: *const c_char);
    fn gtk_entry_get_text(entry: *mut c_void) -> *const c_char;
    fn gtk_label_get_text(label: *mut c_void) -> *const c_char;
    fn gtk_widget_get_visible(widget: *mut c_void) -> gboolean;
    fn gtk_toggle_button_get_active(button: *mut c_void) -> gboolean;
    fn gtk_toggle_button_set_active(button: *mut c_void, active: gboolean);
    fn gtk_combo_box_get_active_id(combo: *mut c_void) -> *const c_char;
    fn gtk_combo_box_set_active_id(combo: *mut c_void, id: *const c_char) -> gboolean;
    fn gtk_widget_destroy(widget: *mut c_void);
    fn e_mail_config_receiving_page_get_type() -> GType;
    fn e_extensible_list_extensions(extensible: *mut c_void, gtype: GType) -> *mut glib_sys::GList;
    fn e_mail_config_service_page_set_email_address(page: *mut c_void, address: *const c_char);
    fn e_config_lookup_new(registry: *mut c_void) -> *mut EConfigLookup;
}

/// GTK is not thread-safe. The tests take this lock for their whole body.
static GTK: Mutex<()> = Mutex::new(());

/// Starts GTK, or returns `false` with no display.
fn gtk() -> bool {
    // SAFETY: no arguments. The caller holds the `GTK` lock.
    let up = unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } != GFALSE;
    if up {
        // SAFETY: plain flags. A GTK warning or critical fails the test.
        unsafe { g_log_set_always_fatal(G_LOG_LEVEL_CRITICAL | G_LOG_LEVEL_WARNING) };
    } else {
        eprintln!("skipped: no display for GTK");
    }
    up
}

/// Runs the pending idles of the default main context. Off the main thread of
/// Evolution, `e_mail_config_page_changed` emits `changed` from an idle.
fn drain() {
    // SAFETY: the default context; the caller holds the `GTK` lock.
    while unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GFALSE) } != GFALSE {}
}

/// A *Receiving Email* page, the JMAP backend that it made, and the registry.
struct Page {
    registry: *mut GObject,
    page: *mut c_void,
    backend: *mut EMailConfigServiceBackend,
    changes: Box<Cell<u32>>,
}

impl Page {
    /// Makes the page. The backend type must exist first: the page makes one
    /// backend per registered type when it is constructed.
    fn new() -> Self {
        let gtype = register_static::<JmapConfigServiceBackend>();
        assert_ne!(gtype, 0, "the setup backend type did not register");
        // SAFETY: an `ESourceRegistry` with no `g_initable_init`: its
        // `instance_init` makes only local tables and settings.
        let registry = unsafe { g_object_new(e_source_registry_get_type(), ptr::null()) };
        // SAFETY: the type is registered by the library, and the registry is
        // the type the property needs. A NULL name ends the list.
        let page = unsafe {
            g_object_new(
                e_mail_config_receiving_page_get_type(),
                c"registry".as_ptr(),
                registry,
                ptr::null::<c_char>(),
            )
        };
        // SAFETY: a new floating widget; the test owns it from now on.
        unsafe { g_object_ref_sink(page.cast()) };
        // SAFETY: a live page. The list holds borrowed extensions; the page
        // keeps them for its life.
        let backend = unsafe {
            let list = e_extensible_list_extensions(page.cast(), gtype);
            assert!(!list.is_null(), "the page made no JMAP backend");
            let backend = (*list).data.cast::<EMailConfigServiceBackend>();
            glib_sys::g_list_free(list);
            backend
        };
        let changes = Box::new(Cell::new(0));
        // SAFETY: `changes` lives in a box that outlives the page, which
        // `Drop` destroys first.
        unsafe {
            g_signal_connect_data(
                page.cast(),
                c"changed".as_ptr(),
                gcallback(count_change as unsafe extern "C" fn(*mut GObject, gpointer)),
                (&*changes as *const Cell<u32>).cast_mut().cast(),
                None,
                0,
            );
        }
        Self {
            registry,
            page: page.cast(),
            backend,
            changes,
        }
    }

    fn vfuncs(&self) -> &EMailConfigServiceBackendClass {
        // SAFETY: a live instance; its class starts with the parent's class.
        unsafe {
            &*(*(self.backend as *mut GTypeInstance))
                .g_class
                .cast::<EMailConfigServiceBackendClass>()
        }
    }

    fn set_address(&self, address: &CStr) {
        // SAFETY: a live page; the page copies the string.
        unsafe { e_mail_config_service_page_set_email_address(self.page, address.as_ptr()) };
    }

    fn set_source(&self, source: &Source) {
        // SAFETY: a live backend and source; the backend takes a reference.
        unsafe { e_mail_config_service_backend_set_source(self.backend, source.0) };
    }

    fn collection(&self) -> *mut ESource {
        // SAFETY: a live backend.
        unsafe { e_mail_config_service_backend_get_collection(self.backend) }
    }

    fn account(&self) -> Account {
        let collection = self.collection();
        assert!(!collection.is_null(), "the backend has no collection");
        // SAFETY: a live source.
        unsafe { read(collection) }
    }

    fn setup_defaults(&self) {
        let setup = self.vfuncs().setup_defaults.expect("setup_defaults");
        // SAFETY: a live backend of this class.
        unsafe { setup(self.backend) };
    }

    fn check_complete(&self) -> bool {
        let check = self.vfuncs().check_complete.expect("check_complete");
        // SAFETY: a live backend of this class.
        unsafe { check(self.backend) != GFALSE }
    }

    fn commit_changes(&self) {
        let commit = self.vfuncs().commit_changes.expect("commit_changes");
        // SAFETY: a live backend of this class.
        unsafe { commit(self.backend) };
    }

    /// Calls `insert_widgets` into a new box and returns the grid it added.
    fn insert_widgets(&self) -> Widgets {
        let insert = self.vfuncs().insert_widgets.expect("insert_widgets");
        // SAFETY: a vertical box, sunk so that the test owns it.
        let parent = unsafe { gtk_box_new(1, 0) };
        // SAFETY: a new floating widget.
        unsafe { g_object_ref_sink(parent.cast()) };
        // SAFETY: a live backend of this class and a live box.
        unsafe { insert(self.backend, parent.cast()) };
        // SAFETY: a live box. The list holds borrowed children.
        let children = unsafe { gtk_container_get_children(parent) };
        let grid = if children.is_null() {
            ptr::null_mut()
        } else {
            // SAFETY: a list of at least one element; the test frees the list.
            let grid = unsafe { (*children).data };
            unsafe { glib_sys::g_list_free(children) };
            grid
        };
        Widgets { parent, grid }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: the test owns both references.
        unsafe {
            gtk_widget_destroy(self.page);
            g_object_unref(self.page.cast());
            g_object_unref(self.registry.cast());
        }
    }
}

/// Counts the `changed` emissions of a page.
unsafe extern "C" fn count_change(_page: *mut GObject, data: gpointer) {
    // SAFETY: `data` is the `Cell` of the `Page`, which outlives the page.
    let cell = unsafe { &*data.cast::<Cell<u32>>() };
    cell.set(cell.get() + 1);
}

/// The box that `insert_widgets` filled, and the grid it put into it.
struct Widgets {
    parent: *mut c_void,
    grid: *mut c_void,
}

impl Widgets {
    fn at(&self, left: c_int, top: c_int) -> *mut c_void {
        assert!(!self.grid.is_null(), "insert_widgets added nothing");
        // SAFETY: a live grid.
        let widget = unsafe { gtk_grid_get_child_at(self.grid, left, top) };
        assert!(!widget.is_null(), "no widget at ({left}, {top})");
        widget
    }

    fn server(&self) -> *mut c_void {
        self.at(1, 0)
    }

    fn port(&self) -> *mut c_void {
        self.at(1, 1)
    }

    fn user(&self) -> *mut c_void {
        self.at(1, 2)
    }

    fn method(&self) -> *mut c_void {
        self.at(1, 3)
    }

    fn secure(&self) -> *mut c_void {
        self.at(0, 4)
    }

    fn status(&self) -> *mut c_void {
        self.at(0, 5)
    }

    fn text(entry: *mut c_void) -> String {
        // SAFETY: a live entry; GTK owns the string.
        unsafe { read_string(gtk_entry_get_text(entry)) }.unwrap_or_default()
    }

    fn type_into(entry: *mut c_void, text: &CStr) {
        // SAFETY: a live entry; GTK copies the string.
        unsafe { gtk_entry_set_text(entry, text.as_ptr()) };
    }

    /// The text of the status label, or `None` when it is hidden.
    fn status_text(&self) -> Option<String> {
        let label = self.status();
        // SAFETY: a live label.
        if unsafe { gtk_widget_get_visible(label) } == GFALSE {
            return None;
        }
        // SAFETY: a live label; GTK owns the string.
        unsafe { read_string(gtk_label_get_text(label)) }
    }
}

impl Drop for Widgets {
    fn drop(&mut self) {
        // SAFETY: the test owns the box.
        unsafe {
            gtk_widget_destroy(self.parent);
            g_object_unref(self.parent.cast());
        }
    }
}

/// A scratch mail account source, as the page gives the backend.
struct Source(*mut ESource);

impl Source {
    fn mail_account(stay_synchronized: bool) -> Self {
        // SAFETY: the documented arguments for a local source.
        let source = unsafe { e_source_new(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
        assert!(!source.is_null(), "e_source_new failed");
        // SAFETY: a live source; each call adds the extension.
        unsafe {
            e_source_get_extension(source, E_SOURCE_EXTENSION_MAIL_ACCOUNT.as_ptr());
            e_source_offline_set_stay_synchronized(
                e_source_get_extension(source, E_SOURCE_EXTENSION_OFFLINE.as_ptr()).cast(),
                if stay_synchronized { GTRUE } else { GFALSE },
            );
        }
        Self(source)
    }

    fn account(&self) -> Account {
        // SAFETY: a live source.
        unsafe { read(self.0) }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: the test owns this reference.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// Tells if a source keeps its mail for offline use.
fn stay_synchronized(source: *mut ESource) -> bool {
    // SAFETY: a live source; the call adds the extension if it is missing.
    unsafe {
        e_source_offline_get_stay_synchronized(
            e_source_get_extension(source, E_SOURCE_EXTENSION_OFFLINE.as_ptr()).cast(),
        ) != GFALSE
    }
}

#[test]
fn setup_defaults_fills_the_account_from_the_address_on_the_page() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    page.set_address(c"alice@example.org");

    page.setup_defaults();

    let account = page.account();
    assert_eq!(account.identity, "alice@example.org");
    assert_eq!(account.connection.host, "example.org");
    assert_eq!(
        account.connection.user.as_deref(),
        Some("alice@example.org")
    );
}

#[test]
fn check_complete_refuses_an_account_with_no_address_and_accepts_one_with_an_address() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    assert!(!page.check_complete(), "Next is sensitive with no address");

    page.set_address(c"alice@example.org");
    assert!(
        page.check_complete(),
        "Next stays insensitive for a typed address"
    );
    assert_eq!(page.account().connection.host, "example.org");
}

#[test]
fn check_complete_on_an_existing_account_keeps_its_server() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    let source = Source::mail_account(false);
    // SAFETY: a live source with a mail account.
    unsafe {
        jmap_config::mail::apply_server(
            source.0,
            &jmap_collection_sync::child_source::Connection {
                host: "jmap.example.net".to_owned(),
                port: Some(8443),
                user: Some("alice".to_owned()),
                auth_method: None,
                secure: true,
            },
        );
    }
    page.set_source(&source);
    page.set_address(c"alice@example.org");

    assert!(page.check_complete());

    let connection = page.account().connection;
    assert_eq!(
        connection.host, "jmap.example.net",
        "the server of the account was replaced"
    );
    assert_eq!(connection.port, Some(8443));
    assert_eq!(connection.user.as_deref(), Some("alice"));
}

#[test]
fn commit_changes_writes_the_server_and_the_offline_option_to_the_mail_source() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    let source = Source::mail_account(false);
    page.set_source(&source);
    page.set_address(c"alice@example.org");
    page.setup_defaults();
    // SAFETY: a live collection.
    unsafe {
        e_source_offline_set_stay_synchronized(
            e_source_get_extension(page.collection(), E_SOURCE_EXTENSION_OFFLINE.as_ptr()).cast(),
            GTRUE,
        );
    }

    page.commit_changes();

    let committed = source.account().connection;
    assert_eq!(
        committed.host, "example.org",
        "the mail source has no server"
    );
    assert_eq!(committed.user.as_deref(), Some("alice@example.org"));
    assert!(
        stay_synchronized(source.0),
        "the offline option was not kept"
    );
}

#[test]
fn commit_changes_leaves_the_mail_source_alone_for_an_incomplete_account() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    let source = Source::mail_account(false);
    page.set_source(&source);

    page.commit_changes();

    assert_eq!(
        source.account().connection.host,
        "",
        "an incomplete account was committed"
    );
}

#[test]
fn the_server_entries_show_and_change_the_account() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    page.set_address(c"alice@example.org");
    page.setup_defaults();
    let widgets = page.insert_widgets();

    assert_eq!(Widgets::text(widgets.server()), "example.org");
    assert_eq!(Widgets::text(widgets.port()), "");
    assert_eq!(Widgets::text(widgets.user()), "alice@example.org");
    // SAFETY: a live check button.
    assert_ne!(
        unsafe { gtk_toggle_button_get_active(widgets.secure()) },
        GFALSE
    );

    Widgets::type_into(widgets.server(), c"jmap.example.net");
    Widgets::type_into(widgets.port(), c"8443");
    Widgets::type_into(widgets.user(), c"alice");
    // SAFETY: a live check button and combo; the id is one of the combo's.
    unsafe {
        gtk_toggle_button_set_active(widgets.secure(), GFALSE);
        assert_ne!(
            gtk_combo_box_set_active_id(widgets.method(), c"none".as_ptr()),
            GFALSE
        );
    }

    let connection = page.account().connection;
    assert_eq!(connection.host, "jmap.example.net");
    assert_eq!(connection.port, Some(8443));
    assert_eq!(connection.user.as_deref(), Some("alice"));
    assert!(!connection.secure);
    // SAFETY: a live combo; GTK owns the string.
    let method = unsafe { read_string(gtk_combo_box_get_active_id(widgets.method())) };
    assert_eq!(method.as_deref(), Some("none"));
}

#[test]
fn a_change_in_an_entry_asks_the_page_again_and_updates_the_status() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    page.set_address(c"alice@example.org");
    page.setup_defaults();
    let widgets = page.insert_widgets();
    assert_eq!(
        widgets.status_text(),
        None,
        "a complete account shows a reason"
    );
    let before = page.changes.get();

    Widgets::type_into(widgets.server(), c"");
    drain();

    assert!(
        page.changes.get() > before,
        "the page was not told about the change"
    );
    let reason = widgets.status_text();
    assert!(
        reason.as_deref().is_some_and(|r| !r.is_empty()),
        "no reason for an account with no server: {reason:?}"
    );

    Widgets::type_into(widgets.server(), c"jmap.example.net");
    assert_eq!(
        widgets.status_text(),
        None,
        "the reason stays after the fix"
    );
}

#[test]
fn the_offline_option_of_an_existing_mail_account_shows_on_the_page() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    let source = Source::mail_account(true);
    page.set_source(&source);
    assert!(!stay_synchronized(page.collection()));

    let _widgets = page.insert_widgets();

    assert!(
        stay_synchronized(page.collection()),
        "the offline option of the account was not offered"
    );
}

/// A lookup with one complete JMAP result of priority 10. The caller owns it.
fn jmap_lookup(page: &Page) -> *mut EConfigLookup {
    // SAFETY: the registry of the page; the lookup takes a reference.
    let lookup = unsafe { e_config_lookup_new(page.registry.cast()) };
    assert!(!lookup.is_null());
    // SAFETY: static strings; the lookup takes the new result.
    unsafe {
        let result = e_config_lookup_result_simple_new(
            E_CONFIG_LOOKUP_RESULT_COLLECTION,
            10,
            GTRUE,
            c"jmap".as_ptr(),
            c"JMAP".as_ptr(),
            c"".as_ptr(),
            ptr::null(),
        );
        e_config_lookup_result_simple_add_string(
            result,
            E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr(),
            c"host".as_ptr(),
            c"jmap.example.net".as_ptr(),
        );
        e_config_lookup_add_result(lookup, result);
    }
    lookup
}

#[test]
fn auto_configure_takes_a_jmap_result_of_the_lookup() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    let lookup = jmap_lookup(&page);
    let auto_configure = page.vfuncs().auto_configure.expect("auto_configure");
    let mut priority: c_int = -1;
    let mut is_complete: gboolean = GFALSE;

    // SAFETY: a live backend and lookup, and two out values.
    let (taken, _) = capture(|| unsafe {
        auto_configure(page.backend, lookup, &mut priority, &mut is_complete)
    });

    assert_ne!(taken, GFALSE, "the JMAP result of the lookup was not taken");
    assert_eq!(priority, 10);
    assert_ne!(is_complete, GFALSE);
    assert_eq!(
        page.account().connection.host,
        "jmap.example.net",
        "the result was not written to the account"
    );
    // SAFETY: the test owns the lookup.
    unsafe { g_object_unref(lookup.cast()) };
}

/// The `trace` log names the account that "Look Up Account Details" fills,
/// and whether the backend took the result of the lookup.
#[test]
fn auto_configure_traces_its_collection_and_its_answer() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    let lookup = jmap_lookup(&page);
    // SAFETY: a live collection source; its UID is a string it owns.
    let uid =
        unsafe { read_string(e_source_get_uid(page.collection())) }.expect("a collection UID");
    let auto_configure = page.vfuncs().auto_configure.expect("auto_configure");
    let mut priority: c_int = -1;
    let mut is_complete: gboolean = GFALSE;

    // SAFETY: a live backend and lookup, and two out values.
    let (_, captured) = capture(|| unsafe {
        auto_configure(page.backend, lookup, &mut priority, &mut is_complete)
    });

    for (name, value) in [
        ("message", "auto_configure vfunc entered"),
        ("collection_uid", uid.as_str()),
        ("message", "auto_configure vfunc answered"),
        ("taken", "true"),
        ("priority", "10"),
        ("is_complete", "true"),
    ] {
        assert!(
            has(&captured, Level::TRACE, name, value),
            "no TRACE {name} = {value}, got {captured:?}"
        );
    }
    // SAFETY: the test owns the lookup.
    unsafe { g_object_unref(lookup.cast()) };
}

/// A lookup with no JMAP result: the `trace` log says that the backend took
/// nothing, and names no priority.
#[test]
fn auto_configure_traces_that_it_took_no_result() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();
    // SAFETY: the registry of the page; the lookup takes a reference.
    let lookup = unsafe { e_config_lookup_new(page.registry.cast()) };
    assert!(!lookup.is_null());
    let auto_configure = page.vfuncs().auto_configure.expect("auto_configure");
    let mut priority: c_int = -1;
    let mut is_complete: gboolean = GFALSE;

    // SAFETY: a live backend and lookup, and two out values.
    let (taken, captured) = capture(|| unsafe {
        auto_configure(page.backend, lookup, &mut priority, &mut is_complete)
    });

    assert_eq!(taken, GFALSE, "an empty lookup gave a result");
    assert!(
        has(&captured, Level::TRACE, "taken", "false"),
        "no TRACE taken = false, got {captured:?}"
    );
    assert!(
        !captured.iter().any(|(_, name, _)| name == "priority"),
        "a priority was traced with no result, got {captured:?}"
    );
    // SAFETY: the test owns the lookup.
    unsafe { g_object_unref(lookup.cast()) };
}

#[test]
fn a_new_account_opens_the_page_with_empty_entries_and_a_reason() {
    let _gtk = GTK.lock().unwrap_or_else(|e| e.into_inner());
    if !gtk() {
        return;
    }
    let page = Page::new();

    // A critical from GTK aborts the test here.
    let widgets = page.insert_widgets();

    assert_eq!(Widgets::text(widgets.server()), "");
    assert_eq!(Widgets::text(widgets.user()), "");
    let reason = widgets.status_text();
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.contains("email address")),
        "no reason for an account with no address: {reason:?}"
    );
    assert_eq!(
        page.account().connection.host,
        "",
        "the page changed the account"
    );
}
