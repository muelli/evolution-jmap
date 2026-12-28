// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The snooze submenu through its surface: a mail reader, the window of the
//! reader, its menu manager and its folder.
//!
//! The reader is a test type that implements `EMailReader`. The extension
//! loads on it as on a reader of Evolution. Each case emits `update-actions`
//! or activates a preset, as Evolution does. The folder belongs to a store of
//! this provider, and the account of the store is a source for a mock server.
//! Thus a change to the internals of the snooze code does not change these
//! tests.
//!
//! The snooze reader has no cancel: a click starts one call, and a failed call
//! is an error. Thus the cancel cases of the account editor pages have no
//! counterpart here.

use std::ffi::{CStr, CString, c_char, c_int, c_uint};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eds_sys::{CamelFolder, CamelStore, e_extensible_get_type, e_extensible_load_extensions};
use evo_sys::{
    EMailReader, EUIAction, EUIManager, GtkWidget, GtkWindow, e_mail_reader_get_type,
    e_ui_action_group_get_action, e_ui_manager_get_action_group, gtk_widget_destroy,
    gtk_window_new,
};
use gio_sys::g_initable_new;
use glib_sys::{
    G_SOURCE_CONTINUE, GError, GFALSE, GList, GPtrArray, GType, g_free, g_list_free,
    g_main_context_iteration, g_ptr_array_add, g_ptr_array_new_with_free_func, g_ptr_array_ref,
    g_ptr_array_unref, g_source_remove, g_strdup, g_timeout_add, gboolean, gpointer,
};
use gobject_sys::{
    GObject, GObjectClass, GParamSpec, GTypeInstance, GValue, g_object_class_override_property,
    g_object_get, g_object_interface_list_properties, g_object_new, g_object_new_with_properties,
    g_object_ref, g_object_ref_sink, g_object_set_data_full, g_object_unref,
    g_param_value_set_default, g_signal_emit_by_name, g_type_check_instance_is_a,
    g_type_default_interface_ref, g_type_default_interface_unref,
};
use jmap_backend_core::subclass::{self, InterfaceDecl, InterfaceImpl, ObjectSubclass};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::mail::{EmailImport, role};

use super::action::{CHECKING, NOT_JMAP, NOT_OFFERED, OFFERED, OFFLINE, TEST_REGISTRY};
use super::reader_ext::JmapSnoozeReaderExtension;
use crate::link::connect_account_tests::{account_source, mock_port};
use crate::link::{SendSource, ShellOffline};

unsafe extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
    fn e_ui_manager_new(customizer_filename: *mut c_char) -> *mut EUIManager;
    fn e_ui_action_get_sensitive(action: *mut EUIAction) -> gboolean;
    fn e_ui_action_get_tooltip(action: *mut EUIAction) -> *const c_char;
    fn gtk_window_list_toplevels() -> *mut GList;
    fn gtk_message_dialog_get_type() -> GType;
    fn gtk_dialog_response(dialog: *mut GtkWidget, response: c_int);
}

/// `GTK_RESPONSE_CLOSE`.
const RESPONSE_CLOSE: c_int = -7;

/// `GTK_WINDOW_TOPLEVEL`.
const TOPLEVEL: c_uint = 0;

/// The longest time that a test waits for a worker answer.
const WAIT: Duration = Duration::from_secs(10);

/// The test reader. Each field is borrowed: the fixture owns the objects.
#[repr(C)]
struct TestReader {
    parent: GObject,
    window: *mut GtkWindow,
    folder: *mut CamelFolder,
    manager: *mut EUIManager,
    uids: *mut GPtrArray,
}

#[repr(C)]
struct TestReaderClass {
    parent_class: GObjectClass,
}

// SAFETY: both structs are #[repr(C)] and start with the GObject structs.
// `GInitiallyUnowned` has the layout of `GObject`.
unsafe impl ObjectSubclass for TestReader {
    const NAME: &'static CStr = c"JmapTestMailReader";
    type Instance = TestReader;
    type Class = TestReaderClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments. The type initialises itself.
        // `EMailReader` requires `GInitiallyUnowned`.
        unsafe { gobject_sys::g_initially_unowned_get_type() }
    }

    fn interfaces() -> Vec<InterfaceDecl> {
        vec![
            InterfaceDecl::filled_by::<ReaderInterface>(),
            // SAFETY: no arguments. The type initialises itself.
            InterfaceDecl::defaults(unsafe { e_extensible_get_type() }),
        ]
    }

    unsafe fn class_init(class: *mut Self::Class) {
        let object_class = class.cast::<GObjectClass>();
        // SAFETY: `class` starts with `GObjectClass`. An implementer must
        // override each property of the interface. The interface is
        // registered, so its default vtable lists them.
        unsafe {
            (*object_class).get_property = Some(get_property);
            (*object_class).set_property = Some(set_property);
            let iface = g_type_default_interface_ref(e_mail_reader_get_type());
            let mut count: c_uint = 0;
            let specs = g_object_interface_list_properties(iface, &mut count);
            for index in 0..count as usize {
                let spec = *specs.add(index);
                g_object_class_override_property(object_class, index as c_uint + 1, (*spec).name);
            }
            g_free(specs.cast());
            g_type_default_interface_unref(iface);
        }
    }
}

/// Gives the default value for each property of the interface.
unsafe extern "C" fn get_property(
    _object: *mut GObject,
    _id: c_uint,
    value: *mut GValue,
    spec: *mut GParamSpec,
) {
    // SAFETY: GObject gives a value of the type of `spec`.
    unsafe { g_param_value_set_default(spec, value) };
}

/// Ignores each write. The snooze code reads none of these properties.
unsafe extern "C" fn set_property(
    _object: *mut GObject,
    _id: c_uint,
    _value: *mut GValue,
    _spec: *mut GParamSpec,
) {
}

/// The start of `EMailReaderInterface` in `e-mail-reader.h`, up to the class
/// handler of `update-actions`. `evo-sys` binds the struct as opaque. GObject
/// allocates the full struct; this code writes only these slots.
#[repr(C)]
struct ReaderVtable {
    parent_interface: gobject_sys::GTypeInterface,
    init_ui_data: Option<unsafe extern "C" fn(*mut EMailReader)>,
    get_ui_manager: Option<unsafe extern "C" fn(*mut EMailReader) -> *mut EUIManager>,
    get_alert_sink: Option<unsafe extern "C" fn(*mut EMailReader) -> gpointer>,
    get_backend: Option<unsafe extern "C" fn(*mut EMailReader) -> gpointer>,
    get_mail_display: Option<unsafe extern "C" fn(*mut EMailReader) -> gpointer>,
    get_hide_deleted: Option<unsafe extern "C" fn(*mut EMailReader) -> gboolean>,
    get_message_list: Option<unsafe extern "C" fn(*mut EMailReader) -> *mut GtkWidget>,
    get_preview_pane: Option<unsafe extern "C" fn(*mut EMailReader) -> gpointer>,
    get_selected_uids: Option<unsafe extern "C" fn(*mut EMailReader) -> *mut GPtrArray>,
    get_selected_uids_with_collapsed_threads:
        Option<unsafe extern "C" fn(*mut EMailReader) -> *mut GPtrArray>,
    get_window: Option<unsafe extern "C" fn(*mut EMailReader) -> *mut GtkWindow>,
    ref_folder: Option<unsafe extern "C" fn(*mut EMailReader) -> *mut CamelFolder>,
    set_folder: Option<unsafe extern "C" fn(*mut EMailReader, *mut CamelFolder)>,
    set_message: Option<unsafe extern "C" fn(*mut EMailReader, *const c_char)>,
    open_selected_mail: Option<unsafe extern "C" fn(*mut EMailReader) -> c_uint>,
    composer_created: Option<unsafe extern "C" fn(*mut EMailReader, gpointer, gpointer)>,
    folder_loaded: Option<unsafe extern "C" fn(*mut EMailReader)>,
    message_loaded: Option<unsafe extern "C" fn(*mut EMailReader, *const c_char, gpointer)>,
    message_seen: Option<unsafe extern "C" fn(*mut EMailReader, *const c_char, gpointer)>,
    show_search_bar: Option<unsafe extern "C" fn(*mut EMailReader)>,
    update_actions: Option<unsafe extern "C" fn(*mut EMailReader, u32)>,
}

/// Fills the four slots of `EMailReaderInterface` that the snooze code calls.
/// It also clears the class handler of `update-actions`: the default handler
/// updates the actions of an Evolution window, which the test window has not.
struct ReaderInterface;

// SAFETY: `ReaderVtable` is the start of the interface struct of
// `e_mail_reader_get_type`, as the installed header declares it, and it
// starts with `GTypeInterface`.
unsafe impl InterfaceImpl for ReaderInterface {
    type Vtable = ReaderVtable;

    fn gtype() -> GType {
        // SAFETY: no arguments. The type initialises itself.
        unsafe { e_mail_reader_get_type() }
    }

    unsafe fn interface_init(vtable: *mut Self::Vtable) {
        // SAFETY: the copy of the vtable of the test reader.
        let vtable = unsafe { &mut *vtable };
        vtable.get_ui_manager = Some(reader_ui_manager);
        vtable.get_selected_uids = Some(reader_selected_uids);
        vtable.get_window = Some(reader_window);
        vtable.ref_folder = Some(reader_ref_folder);
        vtable.update_actions = None;
    }
}

/// # Safety
///
/// `reader` must be a live test reader.
unsafe fn fields<'a>(reader: *mut EMailReader) -> &'a TestReader {
    // SAFETY: per the contract.
    unsafe { &*reader.cast::<TestReader>() }
}

unsafe extern "C" fn reader_ui_manager(reader: *mut EMailReader) -> *mut EUIManager {
    // SAFETY: GObject gives the live reader.
    unsafe { fields(reader) }.manager
}

unsafe extern "C" fn reader_selected_uids(reader: *mut EMailReader) -> *mut GPtrArray {
    // SAFETY: GObject gives the live reader. The caller owns the new reference.
    unsafe { g_ptr_array_ref(fields(reader).uids) }
}

unsafe extern "C" fn reader_window(reader: *mut EMailReader) -> *mut GtkWindow {
    // SAFETY: GObject gives the live reader.
    unsafe { fields(reader) }.window
}

unsafe extern "C" fn reader_ref_folder(reader: *mut EMailReader) -> *mut CamelFolder {
    // SAFETY: GObject gives the live reader. The caller owns the new reference.
    unsafe {
        let folder = fields(reader).folder;
        if folder.is_null() {
            return folder;
        }
        g_object_ref(folder.cast()).cast()
    }
}

/// Tells the directory of one fixture from the next.
static FIXTURES: AtomicUsize = AtomicUsize::new(0);

/// A mail window with one reader. The reader shows one folder of a JMAP
/// account, or no folder, and has a selection.
struct Window {
    service_uid: String,
    session: *mut GObject,
    store: *mut CamelStore,
    folder: *mut CamelFolder,
    window: *mut GtkWidget,
    manager: *mut EUIManager,
    reader: *mut GObject,
    uids: *mut GPtrArray,
    _source: SendSource,
    directory: PathBuf,
}

impl Window {
    /// Opens a window whose reader shows the inbox of an account on the
    /// server at `port`, with `selected` selected. With `jmap_folder` false
    /// the reader shows no folder.
    ///
    /// # Safety
    ///
    /// Call on the GTK test thread, after `gtk_init_check`.
    unsafe fn open(service_uid: &str, port: u16, selected: &[String], jmap_folder: bool) -> Self {
        subclass::register_static::<JmapSnoozeReaderExtension>();
        let reader_type = subclass::register_static::<TestReader>();
        let directory = std::env::temp_dir().join(format!(
            "jmap-snooze-surface-{}-{}",
            std::process::id(),
            FIXTURES.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("a directory for the session");
        let dir = CString::new(directory.to_string_lossy().as_ref()).expect("no NUL in a path");
        let uid = CString::new(service_uid).expect("no NUL in a test uid");

        let source = account_source(service_uid, Some("127.0.0.1"), port, None, "plain/password");
        TEST_REGISTRY.with_borrow_mut(|sources| {
            sources.insert(service_uid.to_owned(), source.as_ptr());
        });

        // SAFETY: variadic construct calls with NUL-terminated property lists
        // and values of the type of each property. Each new reference goes
        // to the fixture, which releases it on drop.
        unsafe {
            let session = g_object_new(
                eds_sys::camel_session_get_type(),
                c"user-data-dir".as_ptr(),
                dir.as_ptr(),
                c"user-cache-dir".as_ptr(),
                dir.as_ptr(),
                ptr::null::<c_char>(),
            );
            let mut error: *mut GError = ptr::null_mut();
            let store = g_initable_new(
                jmap_mail::store::store_type(),
                ptr::null_mut(),
                &mut error,
                c"session".as_ptr(),
                session,
                c"provider".as_ptr(),
                jmap_mail::provider::register(),
                c"uid".as_ptr(),
                uid.as_ptr(),
                ptr::null::<c_char>(),
            )
            .cast::<CamelStore>();
            assert!(error.is_null() && !store.is_null(), "no JMAP store");
            let folder = if jmap_folder {
                g_object_new(
                    jmap_mail::folder::folder_type(),
                    c"full-name".as_ptr(),
                    c"INBOX".as_ptr(),
                    c"display-name".as_ptr(),
                    c"Inbox".as_ptr(),
                    c"parent-store".as_ptr(),
                    store,
                    ptr::null::<c_char>(),
                )
                .cast::<CamelFolder>()
            } else {
                ptr::null_mut()
            };

            let uids = g_ptr_array_new_with_free_func(Some(g_free));
            for uid in selected {
                let uid = CString::new(uid.as_str()).expect("no NUL in a message uid");
                g_ptr_array_add(uids, g_strdup(uid.as_ptr()).cast());
            }

            let window = gtk_window_new(TOPLEVEL);
            let manager = e_ui_manager_new(ptr::null_mut());
            let reader = g_object_new_with_properties(reader_type, 0, ptr::null_mut(), ptr::null());
            g_object_ref_sink(reader.cast());
            let fields = &mut *reader.cast::<TestReader>();
            fields.window = window.cast();
            fields.folder = folder;
            fields.manager = manager;
            fields.uids = uids;
            e_extensible_load_extensions(reader.cast());

            Self {
                service_uid: service_uid.to_owned(),
                session,
                store,
                folder,
                window,
                manager,
                reader,
                uids,
                _source: source,
                directory,
            }
        }
    }

    /// Emits `update-actions`, as Evolution does after a change of the
    /// selection or the folder.
    fn update(&self) {
        // SAFETY: the live reader, and the one `guint` argument of the signal.
        unsafe { g_signal_emit_by_name(self.reader, c"update-actions".as_ptr(), 0 as c_uint) };
    }

    /// The action of `name` in the group of the snooze submenu, or NULL.
    fn action(&self, name: &CStr) -> *mut EUIAction {
        // SAFETY: the live manager. Both names are NUL-terminated.
        unsafe {
            let group = e_ui_manager_get_action_group(self.manager, c"jmap-snooze".as_ptr());
            if group.is_null() {
                return ptr::null_mut();
            }
            e_ui_action_group_get_action(group, name.as_ptr())
        }
    }

    /// Whether the window shows the submenu.
    fn merged(&self) -> bool {
        !self.action(c"jmap-snooze-menu").is_null()
    }

    fn sensitive(&self) -> bool {
        let action = self.action(c"jmap-snooze-menu");
        // SAFETY: a live action of the manager.
        !action.is_null() && unsafe { e_ui_action_get_sensitive(action) } != GFALSE
    }

    fn tooltip(&self) -> String {
        let action = self.action(c"jmap-snooze-menu");
        if action.is_null() {
            return String::new();
        }
        // SAFETY: a live action. The action owns the string.
        unsafe {
            let text = e_ui_action_get_tooltip(action);
            if text.is_null() {
                return String::new();
            }
            CStr::from_ptr(text).to_string_lossy().into_owned()
        }
    }

    /// Clicks the preset of `name`, as the menu does.
    fn click(&self, name: &CStr) {
        let action = self.action(name);
        assert!(!action.is_null(), "no preset {name:?} in the submenu");
        // SAFETY: a live action. `EUIAction` implements `GAction`.
        unsafe { gio_sys::g_action_activate(action.cast(), ptr::null_mut()) };
    }

    /// Closes the window, as the user does. The reader goes with it.
    fn close(&mut self) {
        // SAFETY: the live window and the reference of the fixture to the reader.
        unsafe {
            g_object_unref(self.reader);
            self.reader = ptr::null_mut();
            gtk_widget_destroy(self.window);
            self.window = ptr::null_mut();
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        TEST_REGISTRY.with_borrow_mut(|sources| {
            sources.remove(&self.service_uid);
        });
        if !self.reader.is_null() {
            self.close();
        }
        // SAFETY: the references that `open` took, each released one time.
        unsafe {
            g_ptr_array_unref(self.uids);
            g_object_unref(self.manager.cast());
            if !self.folder.is_null() {
                g_object_unref(self.folder.cast());
            }
            g_object_unref(self.store.cast());
            g_object_unref(self.session);
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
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

/// Runs `body` on the GTK test thread. Skips with no display.
fn on_gtk(body: impl FnOnce() + Send + 'static) {
    crate::gtk_test_main::run(|| {
        // SAFETY: no arguments. GTK stays on this thread for the whole test.
        if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
            eprintln!("skipped: no display for GTK");
            return;
        }
        body();
    });
}

fn text(message: &CStr) -> String {
    message
        .to_str()
        .expect("an ASCII or UTF-8 message")
        .to_owned()
}

/// The ids of `count` new messages in the inbox of the server.
fn seed(server: &MockServer, count: usize) -> Vec<String> {
    let account_id = server.account_id();
    let inbox = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX))
    };
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    (0..count)
        .map(|n| {
            let message = format!("From: a@example.com\r\nSubject: {n}\r\n\r\nHi\r\n");
            let upload = client
                .upload_blob(&account_id, "message/rfc822", message.into_bytes())
                .unwrap();
            let import = EmailImport::new(upload.blob_id, inbox.clone());
            let imported = client.email_import(&account_id, &import).unwrap();
            imported.id.unwrap().to_string()
        })
        .collect()
}

/// The names of the mailboxes of the message `uid`.
fn mailbox_names(server: &MockServer, uid: &str) -> Vec<String> {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    let email = account.emails.get(&Id::new(uid.to_owned())).unwrap();
    email
        .mailbox_ids
        .as_ref()
        .unwrap()
        .keys()
        .map(|id| account.mailboxes.get(id).unwrap().name.clone())
        .collect()
}

fn calls(server: &MockServer, method: &str) -> usize {
    server
        .method_calls()
        .iter()
        .filter(|m| *m == method)
        .count()
}

/// A port with no server: the connect fails at once.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Closes each message dialog that opens, until the drop, and keeps its text.
struct DialogCloser {
    source: c_uint,
    texts: Box<std::cell::RefCell<Vec<String>>>,
}

impl DialogCloser {
    fn start() -> Self {
        let texts = Box::new(std::cell::RefCell::new(Vec::new()));
        // SAFETY: the box outlives the source, which the drop removes.
        let source = unsafe {
            g_timeout_add(
                20,
                Some(close_dialogs),
                ptr::from_ref(texts.as_ref()).cast_mut().cast(),
            )
        };
        Self { source, texts }
    }

    fn texts(&self) -> Vec<String> {
        self.texts.borrow().clone()
    }
}

impl Drop for DialogCloser {
    fn drop(&mut self) {
        // SAFETY: the source that `start` added.
        unsafe { g_source_remove(self.source) };
    }
}

unsafe extern "C" fn close_dialogs(data: gpointer) -> gboolean {
    // SAFETY: the box of a live `DialogCloser`.
    let texts = unsafe { &*data.cast::<std::cell::RefCell<Vec<String>>>() };
    // SAFETY: GTK owns the windows of the list; the list belongs to this code.
    unsafe {
        let list = gtk_window_list_toplevels();
        let mut link = list;
        while !link.is_null() {
            let window = (*link).data.cast::<GObject>();
            if g_type_check_instance_is_a(
                window.cast::<GTypeInstance>(),
                gtk_message_dialog_get_type(),
            ) != GFALSE
            {
                let mut value: *mut c_char = ptr::null_mut();
                g_object_get(window, c"text".as_ptr(), &mut value, ptr::null::<c_char>());
                if !value.is_null() {
                    texts
                        .borrow_mut()
                        .push(CStr::from_ptr(value).to_string_lossy().into_owned());
                    g_free(value.cast());
                }
                gtk_dialog_response(window.cast(), RESPONSE_CLOSE);
            }
            link = (*link).next;
        }
        g_list_free(list);
    }
    G_SOURCE_CONTINUE
}

/// Load: the first `update-actions` merges the submenu. It stays off while
/// the server is asked, and opens when the server offers snooze.
#[test]
fn the_submenu_opens_when_the_server_offers_snooze() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 1);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window =
            unsafe { Window::open("snooze-surface-load", mock_port(&server), &selected, true) };
        assert!(
            !window.merged(),
            "the submenu merged before the first update"
        );

        window.update();
        assert!(window.merged(), "update-actions did not merge the submenu");
        assert!(
            !window.sensitive(),
            "the submenu opened before the server answered"
        );
        assert_eq!(window.tooltip(), text(CHECKING));

        assert!(
            pump_until(|| window.sensitive()),
            "the submenu stays off; tooltip: {:?}",
            window.tooltip()
        );
        assert_eq!(window.tooltip(), text(OFFERED));
    });
}

/// Load: a server without the extension leaves the submenu off and says why.
#[test]
fn a_server_without_snooze_leaves_the_submenu_off() {
    on_gtk(|| {
        let server = MockServer::builder().start();
        let selected = seed(&server, 1);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window = unsafe {
            Window::open(
                "snooze-surface-not-offered",
                mock_port(&server),
                &selected,
                true,
            )
        };
        window.update();
        assert!(
            pump_until(|| window.tooltip() == text(NOT_OFFERED)),
            "no reason on the submenu; tooltip: {:?}",
            window.tooltip()
        );
        assert!(
            !window.sensitive(),
            "the submenu opened on a server without snooze"
        );
    });
}

/// Load: with no selection, or with no folder of this provider, the submenu
/// stays off, and the server is not asked.
#[test]
fn no_selection_or_no_jmap_folder_leaves_the_submenu_off() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 1);
        for (uid, selection, jmap_folder) in [
            ("snooze-surface-no-selection", &[][..], true),
            ("snooze-surface-no-folder", &selected[..], false),
        ] {
            // SAFETY: on the GTK test thread, after `gtk_init_check`.
            let window = unsafe { Window::open(uid, mock_port(&server), selection, jmap_folder) };
            let before = server.method_calls().len();
            window.update();
            pump_for(Duration::from_millis(300));
            assert!(!window.sensitive(), "{uid}: the submenu opened");
            assert_eq!(window.tooltip(), text(NOT_JMAP), "{uid}");
            assert_eq!(
                server.method_calls().len(),
                before,
                "{uid}: the server was asked"
            );
        }
    });
}

/// Error: a server that cannot be reached leaves the submenu off and gives the reason.
#[test]
fn an_unreachable_server_gives_the_reason() {
    on_gtk(|| {
        let selected = vec!["m1".to_owned()];
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window =
            unsafe { Window::open("snooze-surface-unreachable", closed_port(), &selected, true) };
        window.update();
        assert!(
            pump_until(|| window
                .tooltip()
                .starts_with("The account’s server could not be asked")),
            "no reason on the submenu; tooltip: {:?}",
            window.tooltip()
        );
        assert!(!window.sensitive(), "the submenu opened with no server");
    });
}

/// The reader shows a folder of another account before the failed fetch of
/// the first account ends. The failure must not turn off the submenu of the
/// account that the reader shows now.
#[test]
fn a_failed_fetch_of_the_last_account_leaves_the_shown_account_alone() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 1);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let reachable =
            unsafe { Window::open("snooze-surface-shown", mock_port(&server), &selected, true) };
        // SAFETY: as above.
        let window = unsafe { Window::open("snooze-surface-left", closed_port(), &selected, true) };
        window.update();
        // The answer of the fetch waits for the main loop. The reader shows
        // the folder of the other account first. The fixture of that account
        // keeps the folder.
        // SAFETY: the live test reader of `window`, on its own thread.
        unsafe { (*window.reader.cast::<TestReader>()).folder = reachable.folder };
        assert!(
            pump_until(|| window.sensitive()),
            "the failure of the account left turned off the shown account; tooltip: {:?}",
            window.tooltip()
        );
        assert_eq!(window.tooltip(), text(OFFERED));
    });
}

/// Offline: the submenu stays off and gives the reason, and the server is not
/// asked. Online again, the next update asks it.
#[test]
fn an_offline_shell_leaves_the_submenu_off_and_asks_nothing() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 1);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window = unsafe {
            Window::open(
                "snooze-surface-offline",
                mock_port(&server),
                &selected,
                true,
            )
        };
        {
            let _offline = ShellOffline::set(true);
            window.update();
            pump_for(Duration::from_millis(300));
            assert!(!window.sensitive(), "the submenu opened offline");
            assert_eq!(window.tooltip(), text(OFFLINE));
            let known =
                crate::session_cache::shared().lookup("snooze-surface-offline", Instant::now());
            assert!(known.is_none(), "the server was asked");
        }
        window.update();
        assert!(
            pump_until(|| window.sensitive()),
            "the submenu stays off; tooltip: {:?}",
            window.tooltip()
        );

        // The answer of the server is in the cache now.
        let _offline = ShellOffline::set(true);
        window.update();
        assert!(!window.sensitive(), "the submenu stays open offline");
        assert_eq!(window.tooltip(), text(OFFLINE));
    });
}

/// Offline: the shell goes offline while the menu is open. The click says so
/// and sends nothing, and the next click online works.
#[test]
fn a_preset_after_the_shell_went_offline_sends_nothing() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 1);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window = unsafe {
            Window::open(
                "snooze-surface-went-offline",
                mock_port(&server),
                &selected,
                true,
            )
        };
        window.update();
        assert!(pump_until(|| window.sensitive()), "the submenu stays off");
        let closer = DialogCloser::start();
        let before = server.api_requests();
        {
            let _offline = ShellOffline::set(true);
            window.click(c"jmap-snooze-hour");
            assert!(
                pump_until(|| !closer.texts().is_empty()),
                "the click offline shows nothing"
            );
            assert_eq!(closer.texts(), [text(OFFLINE)]);
            assert_eq!(server.api_requests(), before, "the click sent a request");
        }
        window.click(c"jmap-snooze-hour");
        assert!(
            pump_until(|| mailbox_names(&server, &selected[0]) != ["Inbox"]),
            "the click after the reconnect did nothing"
        );
    });
}

/// Write: a preset moves every selected message to the snoozed mailbox.
#[test]
fn a_preset_snoozes_every_selected_message() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 2);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window =
            unsafe { Window::open("snooze-surface-write", mock_port(&server), &selected, true) };
        window.update();
        assert!(pump_until(|| window.sensitive()), "the submenu stays off");

        window.click(c"jmap-snooze-hour");
        assert!(
            pump_until(|| selected
                .iter()
                .all(|uid| mailbox_names(&server, uid) != ["Inbox"])),
            "a selected message stays in the inbox"
        );
        for uid in &selected {
            let names = mailbox_names(&server, uid);
            assert_eq!(names.len(), 1, "{uid} is in {names:?}");
            assert_ne!(names[0], "Inbox", "{uid} is in {names:?}");
        }
    });
}

/// Failed write: the user sees why, and the next click tries again.
#[test]
fn a_failed_snooze_says_so_and_allows_the_next_click() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let _inbox = seed(&server, 0);
        let selected = vec!["no-such-message".to_owned()];
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window =
            unsafe { Window::open("snooze-surface-failed", mock_port(&server), &selected, true) };
        window.update();
        assert!(pump_until(|| window.sensitive()), "the submenu stays off");
        let closer = DialogCloser::start();

        window.click(c"jmap-snooze-hour");
        assert!(
            pump_until(|| !closer.texts().is_empty()),
            "a failed snooze shows nothing"
        );
        assert!(
            closer.texts()[0].starts_with("The message could not be snoozed"),
            "the dialog does not say what failed: {:?}",
            closer.texts()
        );

        let sets = calls(&server, "Email/set");
        window.click(c"jmap-snooze-hour");
        assert!(
            pump_until(|| calls(&server, "Email/set") > sets),
            "the click after a failure sent nothing"
        );
        assert!(
            pump_until(|| closer.texts().len() == 2),
            "the second failure shows nothing"
        );
    });
}

/// Busy: a second click while a snooze runs sends nothing.
#[test]
fn a_second_click_during_a_snooze_sends_nothing() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 1);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let window =
            unsafe { Window::open("snooze-surface-busy", mock_port(&server), &selected, true) };
        window.update();
        assert!(pump_until(|| window.sensitive()), "the submenu stays off");

        let hold = server.hold_next_method("Email/set");
        window.click(c"jmap-snooze-hour");
        assert!(
            pump_until(|| hold.is_held()),
            "the snooze did not reach the server"
        );
        window.click(c"jmap-snooze-tomorrow");
        pump_for(Duration::from_millis(300));
        hold.release();
        assert!(
            pump_until(|| mailbox_names(&server, &selected[0]) != ["Inbox"]),
            "the first snooze did not end"
        );
        pump_for(Duration::from_millis(300));
        assert_eq!(
            calls(&server, "Email/set"),
            1,
            "the second click sent a second snooze"
        );
    });
}

/// Sets the flag that `data` points to.
unsafe extern "C" fn mark_finalized(data: gpointer) {
    // SAFETY: the flag of the test, which outlives the window.
    unsafe { &*data.cast::<AtomicBool>() }.store(true, Ordering::SeqCst);
}

/// Closed mid-call: the window closes while a snooze runs. The answer comes
/// after the close and touches nothing of the window.
#[test]
fn a_window_closed_during_a_snooze_ignores_the_answer() {
    on_gtk(|| {
        let server = MockServer::builder().snooze_extension().start();
        let selected = seed(&server, 1);
        // SAFETY: on the GTK test thread, after `gtk_init_check`.
        let mut window =
            unsafe { Window::open("snooze-surface-closed", mock_port(&server), &selected, true) };
        window.update();
        assert!(pump_until(|| window.sensitive()), "the submenu stays off");
        let closer = DialogCloser::start();

        let finalized = Box::new(AtomicBool::new(false));
        // SAFETY: the live window, and a flag that outlives it. GObject frees
        // object data at finalize. A weak pointer does not do: it clears at
        // dispose, and `gtk_widget_destroy` disposes a window that is still
        // referenced.
        unsafe {
            g_object_set_data_full(
                window.window.cast(),
                c"jmap-test-finalized".as_ptr(),
                ptr::from_ref(finalized.as_ref()).cast_mut().cast(),
                Some(mark_finalized),
            )
        };

        let hold = server.hold_next_method("Email/set");
        window.click(c"jmap-snooze-hour");
        assert!(
            pump_until(|| hold.is_held()),
            "the snooze did not reach the server"
        );
        window.close();
        pump_for(Duration::from_millis(100));
        assert!(
            finalized.load(Ordering::SeqCst),
            "the snooze in flight keeps the closed window alive"
        );
        hold.release();
        assert!(
            pump_until(|| mailbox_names(&server, &selected[0]) != ["Inbox"]),
            "the snooze did not end on the server"
        );
        pump_for(Duration::from_millis(300));
        assert!(
            closer.texts().is_empty(),
            "a dialog opened: {:?}",
            closer.texts()
        );
    });
}
