// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tells if the cache of a child has a change that is not on the server.
//!
//! The address book and calendar factories own these caches. The registry only
//! reads the mark that `ECache` keeps for each object. A removal of the child
//! deletes the cache, so a change with this mark would be lost.

use std::ffi::{CStr, CString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;

use eds_sys::{
    ECache, ECacheClass, e_cache_get_offline_changes, e_cache_get_type, e_cache_initialize_sync,
    e_cache_offline_change_free,
};
use glib_sys::{GError, GFALSE, GType, g_get_user_cache_dir, g_slist_free_full, g_slist_length};
use gobject_sys::g_object_new;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::subclass::{ObjectSubclass, register_static};
use jmap_collection_sync::ChildKind;

use crate::removal::take_message;

/// `ECache` is abstract. The caches of the factories add columns that this check does not read.
pub(crate) struct PlainCache;

// SAFETY: the structs and the parent type are those of `ECache`, with no new field.
unsafe impl ObjectSubclass for PlainCache {
    const NAME: &'static CStr = c"JmapCollectionPlainCache";
    type Instance = ECache;
    type Class = ECacheClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments, and the type system initialises itself.
        unsafe { e_cache_get_type() }
    }
}

/// Returns how many objects in the cache of the child `uid` have an unsent change.
///
/// A child with no cache has none. The `Err` is the reason why the cache cannot be read.
pub(crate) fn unsent_changes(kind: ChildKind, uid: &str) -> Result<u32, String> {
    let file = cache_file(kind, uid);
    // `ECache` makes a file that does not exist.
    if !file.try_exists().map_err(|error| error.to_string())? {
        return Ok(0);
    }
    let file = CString::new(file.into_os_string().into_vec()).map_err(|error| error.to_string())?;
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the type has no construct properties. The path is NUL-terminated and outlives the
    // calls. This function owns the cache, the list with its entries, and the error.
    unsafe {
        let gtype = register_static::<PlainCache>();
        let cache = Owned::<ECache>::from_raw(g_object_new(gtype, ptr::null()).cast())
            .ok_or("no cache object")?;
        let (cache, no_columns, none) = (cache.as_ptr(), ptr::null(), ptr::null_mut());
        if e_cache_initialize_sync(cache, file.as_ptr(), no_columns, none, &mut error) == GFALSE {
            return Err(take_message(error));
        }
        let changes = e_cache_get_offline_changes(cache, none, &mut error);
        let count = g_slist_length(changes);
        g_slist_free_full(changes, Some(e_cache_offline_change_free));
        match error.is_null() {
            true => Ok(count),
            false => Err(take_message(error)),
        }
    }
}

/// The file that `ECalMetaBackend` or `EBookMetaBackend` uses for the source `uid`.
fn cache_file(kind: ChildKind, uid: &str) -> PathBuf {
    // SAFETY: GLib always returns a NUL-terminated string that it never frees.
    let base = unsafe { CStr::from_ptr(g_get_user_cache_dir()) };
    let folder = match kind {
        ChildKind::AddressBook => "addressbook",
        ChildKind::Calendar => "calendar",
    };
    Path::new(std::ffi::OsStr::from_bytes(base.to_bytes()))
        .join("evolution")
        .join(folder)
        .join(uid)
        .join("cache.db")
}
