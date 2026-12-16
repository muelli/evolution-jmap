// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapLookupResult`: the lookup result of a JMAP account. It keeps its values
//! when a later result of the same save writes into the same source.
//!
//! ## The problem
//!
//! The collection account wizard of Evolution 3.56
//! (`e-collection-account-wizard.c`) has one collection source. When the user
//! clicks Finish, it calls `configure_source` of each result that is on, in
//! the order of its list, on that one source. By default, it turns on the
//! first result of each protocol. A server such as Stalwart also serves CalDAV
//! and CardDAV. Thus the CalDAV/CardDAV lookup (`e-webdav-config-lookup.c`)
//! and the SRV lookup (`e-srv-config-lookup.c`) also add a collection result,
//! with protocol "webdav", "caldav" or "carddav". The JMAP result comes first
//! in the list, so a later result writes over it. It sets `backend-name` to
//! "webdav", and the WebDAV lookup also sets the method to "plain/password".
//! The account is then a WebDAV account, and its calendars ask for a
//! password, also when the user saw only "JMAP account (OAuth 2.0)".
//!
//! The order cannot change: the priority of the JMAP result must stay better
//! than IMAP for the mail account assistant (see the `PRIORITY` constant of
//! [`crate::config_lookup`]).
//!
//! ## The fix
//!
//! `configure_source` of this class writes the values of the result, as its
//! parent class does. Then it holds them until the next idle of the main
//! loop. While it holds them, a change to the `[Collection]`,
//! `[Authentication]` or `[Security]` extension of the source makes it write
//! its values again. The wizard calls each `configure_source` of one save
//! synchronously, so the hold covers exactly that save. A later save that
//! does not turn on the JMAP result is not changed.
//!
//! One hold exists for each source. When a second JMAP result writes into the
//! same source in the same save (the user turned on both the OAuth 2.0 and
//! the password result), the hold takes the values of the second result. This
//! is the "the last result wins" rule of the wizard, but only between JMAP
//! results.
//!
//! ## The mail sources
//!
//! The wizard makes a mail account, a transport and an identity only when a
//! result asks for them with `e_config_lookup_get_source`. The Exchange result
//! of evolution-ews does this, so this class does it too. It gives both
//! sources the backend name "jmap" and the server and the authentication
//! method of the collection. The wizard then makes the identity with the email
//! address.
//!
//! The mail account assistant also calls `configure_source`, while it compares
//! its backends. There, `e_config_lookup_get_source` gives the scratch sources
//! of the selected pages, for example IMAP and SMTP. These have no parent. Thus
//! this class writes only into a mail source that is a child of the collection
//! and that has no backend name or "jmap".
//!
//! A server can also have SRV records for IMAP and submission. Then the wizard
//! also lists Mail Receive and Mail Send results and turns them on. It writes
//! them after the collection results, into the same mail sources, and sets
//! the backend names "imapx" and "smtp". Thus this class holds the mail
//! sources too, with the same hold as the collection. While the JMAP result is
//! on, the mail of the account is JMAP. To get IMAP, the user turns off the
//! JMAP result.
//!
//! Call `configure_source` only on the thread of the default main context.
//! The wizard and the mail account assistant do this. The wizard then writes
//! the sources on a worker thread, while a hold can still exist. A change from
//! another thread does not start a hold, because only its own thread knows it.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_COLLECTION,
    E_SOURCE_EXTENSION_MAIL_ACCOUNT, E_SOURCE_EXTENSION_MAIL_TRANSPORT,
    E_SOURCE_EXTENSION_SECURITY, ESource, ESourceBackend, e_source_backend_dup_backend_name,
    e_source_backend_set_backend_name, e_source_get_extension, e_source_get_parent,
    e_source_get_uid, e_source_has_extension,
};
use evo_sys::{
    E_CONFIG_LOOKUP_SOURCE_MAIL_ACCOUNT, E_CONFIG_LOOKUP_SOURCE_MAIL_TRANSPORT, EConfigLookup,
    EConfigLookupResult, EConfigLookupResultSimple, EConfigLookupResultSimpleClass,
    EConfigLookupSourceKind, e_config_lookup_get_source, e_config_lookup_result_simple_get_type,
};
use glib_sys::{G_PRIORITY_DEFAULT_IDLE, GFALSE, GTRUE, GType, gboolean, gpointer, gulong};
use gobject_sys::{
    GObject, GParamSpec, g_object_get_data, g_object_ref, g_object_set_data, g_object_unref,
    g_signal_connect_data, g_signal_handler_disconnect,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::marshal::take_string;
use jmap_backend_core::subclass::ObjectSubclass;
use jmap_backend_core::trampoline::guard;
use jmap_collection_sync::child_source::Connection;

use crate::account;
use crate::mail::{MAIL_BACKEND_NAME, apply_server};

/// The type name. [`crate::config_lookup`] looks the type up by this name.
pub const TYPE_NAME: &CStr = c"JmapConfigLookupResult";

/// The key of the hold on a source, for `g_object_set_data`.
const HOLD_KEY: &CStr = c"jmap-config-lookup-result-hold";

thread_local! {
    /// The address of each live hold that this thread made. `on_notify` finds
    /// a hold here before it reads it, and `release` removes it.
    static LIVE_HOLDS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

/// The extensions whose changes make the hold write its values again.
const WATCHED: [&CStr; 3] = [
    E_SOURCE_EXTENSION_COLLECTION,
    E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_SECURITY,
];

type Configure =
    unsafe extern "C" fn(*mut EConfigLookupResult, *mut EConfigLookup, *mut ESource) -> gboolean;

/// The `configure_source` of `EConfigLookupResultSimple`, which writes the
/// values. `class_init` reads it before it writes over the slot.
static PARENT_CONFIGURE: OnceLock<Configure> = OnceLock::new();

/// The instance struct. It adds no fields.
#[repr(C)]
pub struct JmapLookupResult {
    parent: EConfigLookupResultSimple,
}

/// The class struct. It adds no fields.
#[repr(C)]
pub struct JmapLookupResultClass {
    parent_class: EConfigLookupResultSimpleClass,
}

// SAFETY: both structs are #[repr(C)] and start with the instance struct and
// class struct of EConfigLookupResultSimple, which derives from GObject.
// `evo-sys/tests/layout.rs` pins both sizes against `g_type_query`.
unsafe impl ObjectSubclass for JmapLookupResult {
    const NAME: &'static CStr = TYPE_NAME;
    type Instance = JmapLookupResult;
    type Class = JmapLookupResultClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments, and the type system initialises itself. No
        // class initialiser calls this.
        unsafe { e_config_lookup_result_simple_get_type() }
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // SAFETY: `class` points to the new class struct of this type. GObject
        // has copied the class struct of the parent into it, so the slot holds
        // the parent's function.
        let slot = unsafe { &mut (*class).parent_class.configure_source };
        if let Some(parent) = *slot {
            PARENT_CONFIGURE.get_or_init(|| parent);
        }
        *slot = Some(configure_source);
    }
}

/// The values of one JMAP result, held on one source until the next idle.
struct Hold {
    /// The values to write again.
    values: Values,
    /// A reference. Keeps the source and its extensions alive.
    source: *mut ESource,
    /// Each watched extension and its `notify` handler.
    handlers: Vec<(*mut GObject, gulong)>,
    /// TRUE while this hold writes, so its own changes do not start it again.
    writing: Cell<bool>,
}

/// What a hold writes again.
enum Values {
    /// The values of a JMAP result, on the collection source.
    Result {
        /// A reference. The values to write again.
        result: Cell<*mut EConfigLookupResult>,
        /// A reference. The parent function needs it.
        config_lookup: Cell<*mut EConfigLookup>,
    },
    /// The backend name and the server of the collection, on a mail source.
    Mail {
        /// The extension that holds the backend name.
        extension_name: &'static CStr,
        /// The server of the collection.
        connection: RefCell<Connection>,
    },
}

impl Hold {
    /// Writes the held values into the source.
    ///
    /// # Safety
    ///
    /// All pointers of the hold must be live.
    unsafe fn write(&self) -> gboolean {
        self.writing.set(true);
        let written = match &self.values {
            Values::Result {
                result,
                config_lookup,
            } => match PARENT_CONFIGURE.get() {
                // SAFETY: the hold has a reference to each of the three objects.
                Some(parent) => unsafe { parent(result.get(), config_lookup.get(), self.source) },
                None => GFALSE,
            },
            Values::Mail {
                extension_name,
                connection,
            } => {
                // SAFETY: `mail_hold` checked that the source has this
                // extension, which derives from `ESourceBackend`.
                unsafe {
                    let backend = e_source_get_extension(self.source, extension_name.as_ptr())
                        .cast::<ESourceBackend>();
                    e_source_backend_set_backend_name(backend, MAIL_BACKEND_NAME.as_ptr());
                    apply_server(self.source, &connection.borrow());
                }
                GTRUE
            }
        };
        self.writing.set(false);
        written
    }
}

/// Replaces the object in `cell` with a new reference to `object`.
///
/// # Safety
///
/// `cell` must hold a reference, and `object` must be a live GObject.
unsafe fn replace<T>(cell: &Cell<*mut T>, object: *mut T) {
    // SAFETY: the caller's contract. The new reference comes first, so the
    // swap is correct also when both are the same object.
    unsafe {
        g_object_ref(object.cast());
        g_object_unref(cell.replace(object).cast());
    }
}

/// The `configure_source` slot of this class.
unsafe extern "C" fn configure_source(
    result: *mut EConfigLookupResult,
    config_lookup: *mut EConfigLookup,
    source: *mut ESource,
) -> gboolean {
    guard("JmapLookupResult::configure_source", GFALSE, || unsafe {
        // SAFETY: the wizard gives a live result, lookup and source.
        let written = hold(result, config_lookup, source).write();
        if written != GFALSE {
            configure_mail_sources(config_lookup, source);
        }
        written
    })
}

/// Gives the mail account and the transport of the collection the backend
/// name "jmap" and the server of the collection. The module docs tell which
/// mail sources it changes.
///
/// # Safety
///
/// `config_lookup` and `collection` must be live.
unsafe fn configure_mail_sources(config_lookup: *mut EConfigLookup, collection: *mut ESource) {
    // SAFETY: `collection` is live, and the values were written to it.
    let account = unsafe { account::read(collection) };
    for (kind, extension_name) in [
        (
            E_CONFIG_LOOKUP_SOURCE_MAIL_ACCOUNT,
            E_SOURCE_EXTENSION_MAIL_ACCOUNT,
        ),
        (
            E_CONFIG_LOOKUP_SOURCE_MAIL_TRANSPORT,
            E_SOURCE_EXTENSION_MAIL_TRANSPORT,
        ),
    ] {
        // SAFETY: `config_lookup` is live. The source is NULL or owned by the
        // handler of "get-source" (`transfer none`) during this call.
        let source = unsafe { mail_source(config_lookup, kind, collection, extension_name) };
        if source.is_null() {
            continue;
        }
        // SAFETY: `mail_source` checked that the source has this extension.
        // The handler of "get-source" keeps the source alive during this call.
        unsafe { mail_hold(source, extension_name, &account.connection).write() };
    }
}

/// Returns the mail source of `kind`, or NULL if this class must not write it.
/// A source to write is a child of `collection`, with no backend name or
/// "jmap".
///
/// # Safety
///
/// `config_lookup` and `collection` must be live.
unsafe fn mail_source(
    config_lookup: *mut EConfigLookup,
    kind: EConfigLookupSourceKind,
    collection: *mut ESource,
    extension_name: &CStr,
) -> *mut ESource {
    // SAFETY: `config_lookup` is live. The wizard makes the source on the
    // first call.
    let source = unsafe { e_config_lookup_get_source(config_lookup, kind) };
    if source.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: both sources are live. Each string is owned by its source and
    // lives during the comparison.
    let is_child = unsafe {
        let parent = e_source_get_parent(source);
        let uid = e_source_get_uid(collection);
        !parent.is_null() && !uid.is_null() && CStr::from_ptr(parent) == CStr::from_ptr(uid)
    };
    // SAFETY: `source` is live, and the name is a known extension.
    if !is_child || unsafe { e_source_has_extension(source, extension_name.as_ptr()) } == GFALSE {
        return ptr::null_mut();
    }
    // SAFETY: `source` has the extension, which derives from `ESourceBackend`.
    let backend_name = unsafe {
        take_string(e_source_backend_dup_backend_name(
            e_source_get_extension(source, extension_name.as_ptr()).cast(),
        ))
    };
    match backend_name.as_deref() {
        None | Some("") => source,
        Some(name) if name.as_bytes() == MAIL_BACKEND_NAME.to_bytes() => source,
        Some(_) => ptr::null_mut(),
    }
}

/// Returns the hold of `source`, with `result` as its result. Makes a new
/// hold if the source has none.
///
/// # Safety
///
/// The three pointers must be live.
unsafe fn hold<'a>(
    result: *mut EConfigLookupResult,
    config_lookup: *mut EConfigLookup,
    source: *mut ESource,
) -> &'a Hold {
    // SAFETY: `source` is live. The data is a `Hold` that this function set,
    // and `release` removes it before it frees the hold.
    let existing = unsafe { g_object_get_data(source.cast(), HOLD_KEY.as_ptr()) }.cast::<Hold>();
    if !existing.is_null() {
        // SAFETY: as above. The hold lives until `release`, on a later idle.
        let existing = unsafe { &*existing };
        if let Values::Result {
            result: held_result,
            config_lookup: held_lookup,
        } = &existing.values
        {
            // SAFETY: the hold has references, and the new objects are live.
            unsafe {
                replace(held_result, result);
                replace(held_lookup, config_lookup);
            }
        }
        return existing;
    }

    // SAFETY: each pointer is live. The hold keeps these references until
    // `release`.
    let values = unsafe {
        g_object_ref(result.cast());
        g_object_ref(config_lookup.cast());
        Values::Result {
            result: Cell::new(result),
            config_lookup: Cell::new(config_lookup),
        }
    };
    // SAFETY: `source` is live, and each name is a known extension.
    unsafe { new_hold(source, values, &WATCHED) }
}

/// Returns the hold of the mail source `source`, with `connection` as its
/// server. Makes a new hold if the source has none.
///
/// # Safety
///
/// `source` must be live and have the extension `extension_name`.
unsafe fn mail_hold<'a>(
    source: *mut ESource,
    extension_name: &'static CStr,
    connection: &Connection,
) -> &'a Hold {
    // SAFETY: as in `hold`.
    let existing = unsafe { g_object_get_data(source.cast(), HOLD_KEY.as_ptr()) }.cast::<Hold>();
    if !existing.is_null() {
        // SAFETY: as in `hold`.
        let existing = unsafe { &*existing };
        if let Values::Mail {
            connection: held, ..
        } = &existing.values
        {
            held.replace(connection.clone());
        }
        return existing;
    }
    let values = Values::Mail {
        extension_name,
        connection: RefCell::new(connection.clone()),
    };
    let watched = [
        extension_name,
        E_SOURCE_EXTENSION_AUTHENTICATION,
        E_SOURCE_EXTENSION_SECURITY,
    ];
    // SAFETY: `source` is live, and each name is a known extension.
    unsafe { new_hold(source, values, &watched) }
}

/// Makes a hold of `values` on `source`. It watches the extensions `watched`
/// and ends on the next idle.
///
/// # Safety
///
/// `source` must be live, and each name of `watched` must be a known
/// extension. The references of `values` go to the hold.
unsafe fn new_hold<'a>(source: *mut ESource, values: Values, watched: &[&CStr]) -> &'a Hold {
    // SAFETY: `source` is live. The hold keeps this reference until `release`.
    let hold = Box::into_raw(Box::new(unsafe {
        g_object_ref(source.cast());
        Hold {
            values,
            source,
            handlers: Vec::new(),
            writing: Cell::new(false),
        }
    }));
    for name in watched {
        // SAFETY: `source` is live, and each name is a known extension.
        let extension = unsafe { e_source_get_extension(source, name.as_ptr()) }.cast::<GObject>();
        // SAFETY: `on_notify` has the signature of `notify`. The hold outlives
        // the handler, because `release` disconnects it before it frees the
        // hold.
        let id = unsafe {
            g_signal_connect_data(
                extension.cast(),
                c"notify".as_ptr(),
                gcallback(on_notify as unsafe extern "C" fn(_, _, _)),
                hold.cast(),
                None,
                0,
            )
        };
        // SAFETY: nothing else has the hold yet.
        unsafe { (*hold).handlers.push((extension, id)) };
    }
    LIVE_HOLDS.with(|live| live.borrow_mut().insert(hold as usize));
    // SAFETY: `source` is live. `release` removes the data again.
    unsafe {
        g_object_set_data(source.cast(), HOLD_KEY.as_ptr(), hold.cast());
        glib_sys::g_idle_add_full(G_PRIORITY_DEFAULT_IDLE, Some(release), hold.cast(), None);
        &*hold
    }
}

/// A change to a watched extension: write the held values again, unless this
/// hold makes the change itself or the change comes from another thread.
unsafe extern "C" fn on_notify(_extension: *mut GObject, _pspec: *mut GParamSpec, data: gpointer) {
    guard("JmapLookupResult::on_notify", (), || {
        // Another thread can run this while `release` frees the hold.
        if !LIVE_HOLDS.with(|live| live.borrow().contains(&(data as usize))) {
            return;
        }
        // SAFETY: `data` is a live hold of this thread. Only this thread
        // releases it, and not during this call.
        let hold = unsafe { &*data.cast::<Hold>() };
        if !hold.writing.get() {
            // SAFETY: the hold has references to its objects.
            unsafe { hold.write() };
        }
    });
}

/// The idle callback: ends the hold and frees it.
unsafe extern "C" fn release(data: gpointer) -> gboolean {
    guard("JmapLookupResult::release", GFALSE, || {
        // SAFETY: `data` is the hold that `hold` made, and this is its only
        // release: the idle runs once.
        let hold = unsafe { Box::from_raw(data.cast::<Hold>()) };
        LIVE_HOLDS.with(|live| live.borrow_mut().remove(&(data as usize)));
        // SAFETY: the hold has references to its objects. Disconnect first, so
        // no handler sees a freed hold.
        unsafe {
            for (extension, id) in &hold.handlers {
                g_signal_handler_disconnect(extension.cast(), *id);
            }
            g_object_set_data(
                hold.source.cast(),
                HOLD_KEY.as_ptr(),
                ptr::null_mut::<c_void>(),
            );
            if let Values::Result {
                result,
                config_lookup,
            } = &hold.values
            {
                g_object_unref(result.get().cast());
                g_object_unref(config_lookup.get().cast());
            }
            g_object_unref(hold.source.cast());
        }
        GFALSE
    })
}
