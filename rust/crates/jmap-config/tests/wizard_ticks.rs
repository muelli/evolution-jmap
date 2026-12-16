// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The tick rule of the collection account wizard, on a real GTK results table.
//
// The unit tests of `wizard_ticks` test the plan over plain rows. These tests
// test the part that reads and writes GTK: the emission hook on `switch-page`,
// the search for the table, the check of its columns and the `toggled`
// handler. The wizard of Evolution needs a source registry. Thus each test makes
// a `GtkNotebook` subclass with the type name of the wizard, and puts a table
// with the columns of Evolution 3.56 on its second page.
//
// The tests need a display (for example broadway). With no display, each test
// prints "skipped" and passes.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::Mutex;

use evo_sys::{
    E_CONFIG_LOOKUP_RESULT_COLLECTION, E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE,
    E_CONFIG_LOOKUP_RESULT_MAIL_SEND, EConfigLookupResultKind, e_config_lookup_result_simple_new,
    gtk_notebook_get_type,
};
use glib_sys::{
    G_LOG_LEVEL_CRITICAL, G_LOG_LEVEL_WARNING, GFALSE, GTRUE, GType, g_log_set_always_fatal,
    gboolean, gpointer,
};
use gobject_sys::{
    G_PARAM_READABLE, G_TYPE_BOOLEAN, G_TYPE_STRING, GObject, GObjectClass, GParamSpec, GValue,
    g_object_class_install_property, g_object_new, g_object_ref_sink, g_object_unref,
    g_param_spec_boolean, g_signal_connect_data, g_signal_emit_by_name, g_value_get_boolean,
    g_value_init, g_value_set_boolean, g_value_set_object, g_value_unset,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::subclass::{ObjectSubclass, TypeSizes, register_static};
use jmap_config::lookup_result::JmapLookupResult;
use jmap_config::wizard_ticks;

/// `GtkTreeIter`: a stamp and three pointers.
#[repr(C)]
struct Iter {
    stamp: c_int,
    user_data: [*mut c_void; 3],
}

impl Iter {
    fn new() -> Self {
        Self {
            stamp: 0,
            user_data: [ptr::null_mut(); 3],
        }
    }
}

unsafe extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
    fn gtk_notebook_new() -> *mut c_void;
    fn gtk_notebook_append_page(
        notebook: *mut c_void,
        child: *mut c_void,
        label: *mut c_void,
    ) -> c_int;
    fn gtk_notebook_set_current_page(notebook: *mut c_void, page: c_int);
    fn gtk_box_new(orientation: u32, spacing: c_int) -> *mut c_void;
    fn gtk_container_add(container: *mut c_void, widget: *mut c_void);
    fn gtk_label_new(text: *const c_char) -> *mut c_void;
    fn gtk_widget_destroy(widget: *mut c_void);
    fn gtk_widget_show_all(widget: *mut c_void);
    fn gtk_tree_store_newv(n_columns: c_int, types: *mut GType) -> *mut c_void;
    fn gtk_tree_store_append(store: *mut c_void, iter: *mut Iter, parent: *mut Iter);
    fn gtk_tree_store_set_value(
        store: *mut c_void,
        iter: *mut Iter,
        column: c_int,
        value: *mut GValue,
    );
    fn gtk_tree_model_get_iter_from_string(
        model: *mut c_void,
        iter: *mut Iter,
        path: *const c_char,
    ) -> gboolean;
    fn gtk_tree_model_get_value(
        model: *mut c_void,
        iter: *mut Iter,
        column: c_int,
        value: *mut GValue,
    );
    fn gtk_tree_view_new_with_model(model: *mut c_void) -> *mut c_void;
    fn gtk_tree_view_column_new() -> *mut c_void;
    fn gtk_tree_view_column_pack_start(column: *mut c_void, cell: *mut c_void, expand: gboolean);
    fn gtk_tree_view_append_column(view: *mut c_void, column: *mut c_void) -> c_int;
    fn gtk_cell_renderer_toggle_new() -> *mut c_void;
    fn e_config_lookup_result_get_type() -> GType;
}

/// The columns of the results table in Evolution 3.56.
const ENABLED: c_int = 0;
const SENSITIVE: c_int = 3;
const IS_COLLECTION_GROUP: c_int = 4;
const RESULT: c_int = 9;

/// GTK is not thread-safe. The tests take this lock for their whole body.
static GTK: Mutex<()> = Mutex::new(());

/// A stand-in for `ECollectionAccountWizard`: a `GtkNotebook` with the type
/// name of the wizard and its `can-run` property.
#[repr(C)]
struct FakeWizard {
    parent: GObject,
}

#[repr(C)]
struct FakeWizardClass {
    parent_class: GObjectClass,
}

// SAFETY: both structs start with the GObject structs, and `type_sizes` gives
// the sizes of the `GtkNotebook` parent. The subclass adds no fields.
unsafe impl ObjectSubclass for FakeWizard {
    const NAME: &'static CStr = c"ECollectionAccountWizard";
    type Instance = FakeWizard;
    type Class = FakeWizardClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments; GTK registers the type on the first call.
        unsafe { gtk_notebook_get_type() }
    }

    fn type_sizes() -> TypeSizes {
        TypeSizes::of_parent(Self::parent_type())
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // SAFETY: `class` is the new class struct, and the names are static.
        unsafe {
            (*class).parent_class.get_property = Some(get_can_run);
            g_object_class_install_property(
                class.cast(),
                1,
                g_param_spec_boolean(
                    c"can-run".as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    GFALSE,
                    G_PARAM_READABLE,
                ),
            );
        }
    }
}

/// The getter of `can-run`. The tests count its notifications only.
unsafe extern "C" fn get_can_run(
    _object: *mut GObject,
    _id: u32,
    value: *mut GValue,
    _pspec: *mut GParamSpec,
) {
    // SAFETY: GObject gives a value of the boolean property.
    unsafe { g_value_set_boolean(value, GFALSE) };
}

/// Counts the `notify::can-run` emissions of a wizard.
unsafe extern "C" fn count_notify(_object: *mut GObject, _pspec: *mut GParamSpec, data: gpointer) {
    // SAFETY: `data` is the `Cell` of the test, which outlives the wizard.
    unsafe { (*data.cast::<Cell<u32>>()).set((*data.cast::<Cell<u32>>()).get() + 1) };
}

/// The `toggled` handler of the wizard: it flips the check box of the row.
unsafe extern "C" fn flip_like_the_wizard(
    _renderer: *mut c_void,
    path: *const c_char,
    model: gpointer,
) {
    // SAFETY: GTK gives the path string, and `model` is the live store.
    unsafe {
        let on = read(model, &CStr::from_ptr(path).to_string_lossy(), ENABLED);
        write(model, &CStr::from_ptr(path).to_string_lossy(), ENABLED, !on);
    }
}

/// Starts GTK, or returns `false` with no display.
fn gtk() -> bool {
    // SAFETY: no arguments. The caller holds the `GTK` lock.
    let up = unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } != GFALSE;
    if up {
        // SAFETY: plain flags. A GTK warning or critical fails the test.
        unsafe { g_log_set_always_fatal(G_LOG_LEVEL_CRITICAL | G_LOG_LEVEL_WARNING) };
        wizard_ticks::install();
    } else {
        eprintln!("skipped: no display for GTK");
    }
    up
}

/// The column types of the results table.
fn wizard_columns() -> [GType; 10] {
    // SAFETY: no arguments; the call registers the interface type.
    let result = unsafe { e_config_lookup_result_get_type() };
    let b = G_TYPE_BOOLEAN;
    let s = G_TYPE_STRING;
    [b, b, b, b, b, b, s, s, s, result]
}

/// A result of the lookup. `jmap` selects the JMAP subclass.
fn lookup_result(kind: EConfigLookupResultKind, jmap: bool) -> *mut GObject {
    if jmap {
        // SAFETY: the type is registered, and each value has the C type of its
        // property. A NULL name ends the list.
        unsafe {
            g_object_new(
                register_static::<JmapLookupResult>(),
                c"kind".as_ptr(),
                kind,
                c"protocol".as_ptr(),
                c"jmap".as_ptr(),
                c"display-name".as_ptr(),
                c"JMAP".as_ptr(),
                ptr::null::<c_char>(),
            )
        }
    } else {
        // SAFETY: static strings; the result is a new reference.
        unsafe {
            e_config_lookup_result_simple_new(
                kind,
                0,
                GTRUE,
                c"other".as_ptr(),
                c"Other".as_ptr(),
                c"".as_ptr(),
                ptr::null(),
            )
        }
        .cast()
    }
}

/// Adds a row. A group has no result.
///
/// # Safety
///
/// `store` is a live tree store with the wizard columns.
unsafe fn add_row(
    store: *mut c_void,
    parent: Option<&mut Iter>,
    enabled: bool,
    collection_group: bool,
    result: Option<(EConfigLookupResultKind, bool)>,
) -> Iter {
    let mut iter = Iter::new();
    // SAFETY: by the contract of this function; GTK fills `iter`.
    unsafe {
        gtk_tree_store_append(
            store,
            &mut iter,
            parent.map_or(ptr::null_mut(), |p| p as *mut Iter),
        );
        for (column, on) in [
            (ENABLED, enabled),
            (SENSITIVE, true),
            (IS_COLLECTION_GROUP, collection_group),
        ] {
            let mut value: GValue = std::mem::zeroed();
            g_value_init(&mut value, G_TYPE_BOOLEAN);
            g_value_set_boolean(&mut value, if on { GTRUE } else { GFALSE });
            gtk_tree_store_set_value(store, &mut iter, column, &mut value);
            g_value_unset(&mut value);
        }
        if let Some((kind, jmap)) = result {
            let object = lookup_result(kind, jmap);
            let mut value: GValue = std::mem::zeroed();
            g_value_init(&mut value, e_config_lookup_result_get_type());
            g_value_set_object(&mut value, object.cast());
            gtk_tree_store_set_value(store, &mut iter, RESULT, &mut value);
            g_value_unset(&mut value);
            g_object_unref(object.cast());
        }
    }
    iter
}

/// The table after a lookup on a server with JMAP, CalDAV, IMAP and SMTP, with
/// the ticks of the wizard: "0" Collection with "0:0" JMAP and "0:1" CalDAV,
/// "1" Mail Receive with "1:0" IMAP, "2" Mail Send with "2:0" SMTP.
///
/// # Safety
///
/// `store` is a live, empty tree store with the wizard columns.
unsafe fn fill(store: *mut c_void) {
    // SAFETY: by the contract of this function.
    unsafe {
        let mut collection = add_row(store, None, true, true, None);
        let jmap = Some((E_CONFIG_LOOKUP_RESULT_COLLECTION, true));
        add_row(store, Some(&mut collection), true, false, jmap);
        let caldav = Some((E_CONFIG_LOOKUP_RESULT_COLLECTION, false));
        add_row(store, Some(&mut collection), true, false, caldav);
        for kind in [
            E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE,
            E_CONFIG_LOOKUP_RESULT_MAIL_SEND,
        ] {
            let mut group = add_row(store, None, true, false, None);
            add_row(store, Some(&mut group), true, false, Some((kind, false)));
        }
    }
}

/// Reads a boolean column of the row at `path`.
///
/// # Safety
///
/// `model` is a live tree model with the row and a boolean `column`.
unsafe fn read(model: *mut c_void, path: &str, column: c_int) -> bool {
    let path = std::ffi::CString::new(path).unwrap();
    let mut iter = Iter::new();
    // SAFETY: by the contract of this function.
    unsafe {
        assert_ne!(
            gtk_tree_model_get_iter_from_string(model, &mut iter, path.as_ptr()),
            GFALSE
        );
        let mut value: GValue = std::mem::zeroed();
        gtk_tree_model_get_value(model, &mut iter, column, &mut value);
        let on = g_value_get_boolean(&value) != GFALSE;
        g_value_unset(&mut value);
        on
    }
}

/// Writes a boolean column of the row at `path`.
///
/// # Safety
///
/// `store` is a live tree store with the row and a boolean `column`.
unsafe fn write(store: *mut c_void, path: &str, column: c_int, on: bool) {
    let path = std::ffi::CString::new(path).unwrap();
    let mut iter = Iter::new();
    // SAFETY: by the contract of this function.
    unsafe {
        assert_ne!(
            gtk_tree_model_get_iter_from_string(store, &mut iter, path.as_ptr()),
            GFALSE
        );
        let mut value: GValue = std::mem::zeroed();
        g_value_init(&mut value, G_TYPE_BOOLEAN);
        g_value_set_boolean(&mut value, if on { GTRUE } else { GFALSE });
        gtk_tree_store_set_value(store, &mut iter, column, &mut value);
        g_value_unset(&mut value);
    }
}

/// A notebook with a filled results table on its second page.
struct Wizard {
    notebook: *mut c_void,
    store: *mut c_void,
    renderer: *mut c_void,
    notified: Box<Cell<u32>>,
}

impl Wizard {
    /// Makes the notebook. `notebook_type` is the fake wizard type or another
    /// notebook type, and `columns` are the column types of the table. The
    /// first ten columns must have the types that `fill` writes.
    ///
    /// # Safety
    ///
    /// Call with GTK started and the `GTK` lock held.
    unsafe fn new(notebook_type: GType, mut columns: Vec<GType>) -> Self {
        let notified = Box::new(Cell::new(0));
        // SAFETY: GTK is started; each call gets live widgets of this function.
        unsafe {
            let notebook: *mut c_void = if notebook_type == gtk_notebook_get_type() {
                gtk_notebook_new()
            } else {
                g_object_new(notebook_type, ptr::null::<c_char>()).cast()
            };
            g_object_ref_sink(notebook.cast());
            let store = gtk_tree_store_newv(columns.len() as c_int, columns.as_mut_ptr());
            fill(store);
            let view = gtk_tree_view_new_with_model(store);
            let column = gtk_tree_view_column_new();
            let renderer = gtk_cell_renderer_toggle_new();
            gtk_tree_view_column_pack_start(column, renderer, GFALSE);
            gtk_tree_view_append_column(view, column);
            g_signal_connect_data(
                renderer.cast(),
                c"toggled".as_ptr(),
                gcallback(
                    flip_like_the_wizard
                        as unsafe extern "C" fn(*mut c_void, *const c_char, gpointer),
                ),
                store,
                None,
                0,
            );
            // The wizard keeps the table in a box on its second page. A
            // notebook skips a hidden page, thus each page is shown first.
            let page = gtk_box_new(1, 0);
            gtk_container_add(page, gtk_label_new(c"Results".as_ptr()));
            gtk_container_add(page, view);
            let first = gtk_label_new(c"Lookup".as_ptr());
            let last = gtk_label_new(c"Finish".as_ptr());
            for child in [first, page, last] {
                gtk_widget_show_all(child);
                gtk_notebook_append_page(notebook, child, ptr::null_mut());
            }
            if notebook_type != gtk_notebook_get_type() {
                g_signal_connect_data(
                    notebook.cast(),
                    c"notify::can-run".as_ptr(),
                    gcallback(
                        count_notify
                            as unsafe extern "C" fn(*mut GObject, *mut GParamSpec, gpointer),
                    ),
                    (&raw const *notified).cast_mut().cast(),
                    None,
                    0,
                );
            }
            Self {
                notebook,
                store,
                renderer,
                notified,
            }
        }
    }

    /// The fake wizard with the table of Evolution 3.56.
    ///
    /// # Safety
    ///
    /// Call with GTK started and the `GTK` lock held.
    unsafe fn standard() -> Self {
        // SAFETY: by the contract of this function.
        unsafe { Self::new(register_static::<FakeWizard>(), wizard_columns().to_vec()) }
    }

    fn show(&self, page: c_int) {
        // SAFETY: the notebook is live and has three pages.
        unsafe { gtk_notebook_set_current_page(self.notebook, page) };
    }

    /// The user clicks the check box of the row at `path`.
    fn click(&self, path: &str) {
        let path = std::ffi::CString::new(path).unwrap();
        // SAFETY: the renderer is live, and `toggled` takes a path string.
        unsafe { g_signal_emit_by_name(self.renderer.cast(), c"toggled".as_ptr(), path.as_ptr()) };
    }

    fn enabled(&self, path: &str) -> bool {
        // SAFETY: the store is live and has the wizard rows.
        unsafe { read(self.store, path, ENABLED) }
    }

    fn sensitive(&self, path: &str) -> bool {
        // SAFETY: the store is live and has the wizard rows.
        unsafe { read(self.store, path, SENSITIVE) }
    }

    /// The ticks of all rows, in the order of `fill`.
    fn ticks(&self) -> [bool; 7] {
        ["0", "0:0", "0:1", "1", "1:0", "2", "2:0"].map(|path| self.enabled(path))
    }
}

impl Drop for Wizard {
    fn drop(&mut self) {
        // SAFETY: the references that `new` took.
        unsafe {
            gtk_widget_destroy(self.notebook);
            g_object_unref(self.notebook.cast());
            g_object_unref(self.store.cast());
        }
    }
}

/// The ticks of the wizard before the rule.
const ALL_TICKED: [bool; 7] = [true; 7];

#[test]
fn the_results_page_unticks_the_other_parts_while_jmap_is_ticked() {
    let _gtk = GTK.lock().unwrap_or_else(|poison| poison.into_inner());
    if !gtk() {
        return;
    }
    // SAFETY: GTK is started, and the lock is held.
    let wizard = unsafe { Wizard::standard() };
    wizard.show(1);
    assert_eq!(
        wizard.ticks(),
        [true, true, false, false, true, false, true],
        "JMAP stays; CalDAV, Mail Receive and Mail Send are unticked"
    );
    assert!(!wizard.sensitive("1:0") && !wizard.sensitive("2:0"));
    assert!(wizard.sensitive("0:0") && wizard.sensitive("0:1"));
    assert_eq!(
        wizard.notified.get(),
        1,
        "the wizard checks its Next button again"
    );
}

#[test]
fn the_results_page_changes_nothing_while_jmap_is_not_ticked() {
    let _gtk = GTK.lock().unwrap_or_else(|poison| poison.into_inner());
    if !gtk() {
        return;
    }
    // SAFETY: GTK is started, and the lock is held.
    let wizard = unsafe { Wizard::standard() };
    // SAFETY: the store is live and has the row.
    unsafe { write(wizard.store, "0:0", ENABLED, false) };
    wizard.show(1);
    assert_eq!(wizard.ticks(), [true, false, true, true, true, true, true]);
    assert_eq!(wizard.notified.get(), 0);
}

#[test]
fn another_page_of_the_wizard_changes_nothing() {
    let _gtk = GTK.lock().unwrap_or_else(|poison| poison.into_inner());
    if !gtk() {
        return;
    }
    // SAFETY: GTK is started, and the lock is held.
    let wizard = unsafe { Wizard::standard() };
    wizard.show(2);
    assert_eq!(wizard.ticks(), ALL_TICKED);
    assert_eq!(wizard.notified.get(), 0);
}

#[test]
fn a_notebook_that_is_not_the_wizard_changes_nothing() {
    let _gtk = GTK.lock().unwrap_or_else(|poison| poison.into_inner());
    if !gtk() {
        return;
    }
    // SAFETY: GTK is started, and the lock is held. The fake type is
    // registered, so the hook can tell the two apart.
    let wizard = unsafe {
        register_static::<FakeWizard>();
        Wizard::new(gtk_notebook_get_type(), wizard_columns().to_vec())
    };
    wizard.show(1);
    assert_eq!(wizard.ticks(), ALL_TICKED);
}

#[test]
fn a_table_with_other_columns_is_not_the_results_table() {
    let _gtk = GTK.lock().unwrap_or_else(|poison| poison.into_inner());
    if !gtk() {
        return;
    }
    // One string column is a boolean: a different version of Evolution.
    let mut columns = wizard_columns();
    columns[6] = G_TYPE_BOOLEAN;
    // SAFETY: GTK is started, and the lock is held.
    let wizard = unsafe { Wizard::new(register_static::<FakeWizard>(), columns.to_vec()) };
    wizard.show(1);
    assert_eq!(wizard.ticks(), ALL_TICKED);
    assert_eq!(wizard.notified.get(), 0);
}

#[test]
fn ticking_a_mail_group_unticks_jmap() {
    let _gtk = GTK.lock().unwrap_or_else(|poison| poison.into_inner());
    if !gtk() {
        return;
    }
    // SAFETY: GTK is started, and the lock is held.
    let wizard = unsafe { Wizard::standard() };
    wizard.show(1);
    wizard.click("1");
    assert_eq!(
        wizard.ticks(),
        [true, false, false, true, true, false, true],
        "the user's choice of IMAP unticks JMAP"
    );
    assert_eq!(wizard.notified.get(), 2);
}

#[test]
fn ticking_jmap_again_unticks_the_mail_group() {
    let _gtk = GTK.lock().unwrap_or_else(|poison| poison.into_inner());
    if !gtk() {
        return;
    }
    // SAFETY: GTK is started, and the lock is held.
    let wizard = unsafe { Wizard::standard() };
    wizard.show(1);
    wizard.click("1");
    // A second visit of the page connects no second handler.
    wizard.show(0);
    wizard.show(1);
    wizard.click("0:0");
    assert_eq!(
        wizard.ticks(),
        [true, true, false, false, true, false, true]
    );
    assert!(!wizard.sensitive("1:0"));
}
