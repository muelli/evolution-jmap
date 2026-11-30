// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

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
//! Call `configure_source` only on the thread of the default main context.
//! The wizard and the mail account assistant do this.

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_COLLECTION, E_SOURCE_EXTENSION_SECURITY,
    ESource, e_source_get_extension,
};
use evo_sys::{
    EConfigLookup, EConfigLookupResult, EConfigLookupResultSimple, EConfigLookupResultSimpleClass,
    e_config_lookup_result_simple_get_type,
};
use glib_sys::{G_PRIORITY_DEFAULT_IDLE, GFALSE, GType, gboolean, gpointer, gulong};
use gobject_sys::{
    GObject, GParamSpec, g_object_get_data, g_object_ref, g_object_set_data, g_object_unref,
    g_signal_connect_data, g_signal_handler_disconnect,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::subclass::ObjectSubclass;
use jmap_backend_core::trampoline::guard;

/// The type name. [`crate::config_lookup`] looks the type up by this name.
pub const TYPE_NAME: &CStr = c"JmapConfigLookupResult";

/// The key of the hold on a source, for `g_object_set_data`.
const HOLD_KEY: &CStr = c"jmap-config-lookup-result-hold";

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
    /// A reference. The values to write again.
    result: Cell<*mut EConfigLookupResult>,
    /// A reference. The parent function needs it.
    config_lookup: Cell<*mut EConfigLookup>,
    /// A reference. Keeps the source and its extensions alive.
    source: *mut ESource,
    /// Each watched extension and its `notify` handler.
    handlers: Vec<(*mut GObject, gulong)>,
    /// TRUE while this hold writes, so its own changes do not start it again.
    writing: Cell<bool>,
}

impl Hold {
    /// Writes the values of the held result into the source.
    ///
    /// # Safety
    ///
    /// All pointers of the hold must be live.
    unsafe fn write(&self) -> gboolean {
        let Some(parent) = PARENT_CONFIGURE.get() else {
            return GFALSE;
        };
        self.writing.set(true);
        // SAFETY: the hold has a reference to each of the three objects.
        let written = unsafe { parent(self.result.get(), self.config_lookup.get(), self.source) };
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
        hold(result, config_lookup, source).write()
    })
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
        // SAFETY: the hold has references, and the new objects are live.
        unsafe {
            replace(&existing.result, result);
            replace(&existing.config_lookup, config_lookup);
        }
        return existing;
    }

    // SAFETY: each pointer is live. The hold keeps these references until
    // `release`.
    let hold = Box::into_raw(Box::new(unsafe {
        g_object_ref(result.cast());
        g_object_ref(config_lookup.cast());
        g_object_ref(source.cast());
        Hold {
            result: Cell::new(result),
            config_lookup: Cell::new(config_lookup),
            source,
            handlers: Vec::new(),
            writing: Cell::new(false),
        }
    }));
    for name in WATCHED {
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
    // SAFETY: `source` is live. `release` removes the data again.
    unsafe {
        g_object_set_data(source.cast(), HOLD_KEY.as_ptr(), hold.cast());
        glib_sys::g_idle_add_full(G_PRIORITY_DEFAULT_IDLE, Some(release), hold.cast(), None);
        &*hold
    }
}

/// A change to a watched extension: write the held values again, unless this
/// hold makes the change itself.
unsafe extern "C" fn on_notify(_extension: *mut GObject, _pspec: *mut GParamSpec, data: gpointer) {
    guard("JmapLookupResult::on_notify", (), || {
        // SAFETY: `data` is the hold, which lives until `release` disconnects
        // this handler.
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
            g_object_unref(hold.result.get().cast());
            g_object_unref(hold.config_lookup.get().cast());
            g_object_unref(hold.source.cast());
        }
        GFALSE
    })
}
