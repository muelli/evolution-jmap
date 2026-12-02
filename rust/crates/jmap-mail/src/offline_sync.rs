// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `CamelOfflineStore` vfunc that gives the folders for an offline sync.
//!
//! Before Evolution goes offline, `camel_offline_store_prepare_for_offline_sync`
//! downloads each folder that `dup_downsync_folders` gives and that
//! `camel_offline_folder_can_downsync` accepts. The default of
//! `CamelOfflineStore` gives only the open folders. With the account option
//! "Synchronize remote mail locally in all folders" (`stay-synchronized`),
//! the user asks for all folders, also the ones that the user never opened.
//! IMAPX overrides the vfunc for the same reason
//! (`imapx_store_dup_downsync_folders`).
//!
//! A folder that this store opens for the first time does a refresh from the
//! server ([`crate::folders`]). Evolution also calls this vfunc on its main
//! thread, through `camel_offline_store_requires_downsync`. On that thread
//! the vfunc gives only the open folders, so that the user interface does
//! not wait for the server. The sync itself runs on a worker thread.

use std::ffi::CString;
use std::ptr;

use eds_sys::{
    CAMEL_STORE_FOLDER_NONE, CamelOfflineFolder, CamelOfflineSettings, CamelOfflineStore,
    CamelOfflineStoreClass, CamelService, CamelStore, camel_offline_folder_can_downsync,
    camel_offline_settings_get_stay_synchronized, camel_service_ref_settings,
    camel_store_dup_opened_folders, camel_store_get_folder_sync,
};
use glib_sys::{
    GFALSE, GPtrArray, g_main_context_default, g_main_context_is_owner, g_ptr_array_add,
    g_ptr_array_new,
};
use gobject_sys::g_object_unref;
use jmap_backend_core::trampoline::guard;

use crate::store::JmapStore;

/// Writes the vfunc of this module into the class struct.
///
/// # Safety
///
/// `class` must point to an initialised `CamelOfflineStoreClass` of a type
/// whose instances are [`JmapStore`]s.
pub unsafe fn install_vfuncs(class: *mut CamelOfflineStoreClass) {
    // SAFETY: the contract above.
    unsafe { (*class).dup_downsync_folders = Some(dup_downsync_folders) };
}

/// Tells if the account option "Synchronize remote mail locally in all
/// folders" is on.
///
/// # Safety
///
/// `store` must be a live `CamelStore` whose settings are a
/// `CamelOfflineSettings`.
unsafe fn stays_synchronized(store: *mut CamelStore) -> bool {
    // SAFETY: the contract above. The call returns one reference, which is
    // released here.
    unsafe {
        let settings = camel_service_ref_settings(store.cast::<CamelService>());
        if settings.is_null() {
            return false;
        }
        let on =
            camel_offline_settings_get_stay_synchronized(settings.cast::<CamelOfflineSettings>())
                != GFALSE;
        g_object_unref(settings.cast());
        on
    }
}

/// The vfunc of `camel_offline_store_dup_downsync_folders`.
///
/// The caller unrefs each folder and frees the array, so the array has no
/// free function and each element is one reference.
unsafe extern "C" fn dup_downsync_folders(offline: *mut CamelOfflineStore) -> *mut GPtrArray {
    let store = offline.cast::<CamelStore>();
    // SAFETY: Camel calls the vfunc with a live store of this class.
    let opened = || unsafe { camel_store_dup_opened_folders(store) };
    guard("dup_downsync_folders", ptr::null_mut(), || {
        // SAFETY: as above. The settings of this class are `JmapSettings`,
        // which derive from `CamelOfflineSettings`.
        if !unsafe { stays_synchronized(store) } {
            return opened();
        }
        // SAFETY: no arguments; the call only reads the owner of a context.
        if unsafe { g_main_context_is_owner(g_main_context_default()) } != GFALSE {
            return opened();
        }
        // SAFETY: as above.
        let Some(instance) = (unsafe { JmapStore::borrow(store) }) else {
            return opened();
        };
        let Ok(tree) = instance.folders(0) else {
            return opened();
        };

        // SAFETY: a new array with no free function, as the caller expects.
        let folders = unsafe { g_ptr_array_new() };
        for info in tree.iter() {
            let Ok(path) = CString::new(info.path.as_str()) else {
                continue;
            };
            // SAFETY: a live store, a NUL-terminated path alive across the
            // call, and no cancellable and no error. A folder that does not
            // open is not synchronized; the next sync tries it again.
            let folder = unsafe {
                camel_store_get_folder_sync(
                    store,
                    path.as_ptr(),
                    CAMEL_STORE_FOLDER_NONE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if folder.is_null() {
                continue;
            }
            // SAFETY: a folder of this store, so a `JmapFolder`, which
            // derives from `CamelOfflineFolder`. The array takes the one
            // reference, or it is released here.
            unsafe {
                if camel_offline_folder_can_downsync(folder.cast::<CamelOfflineFolder>()) != GFALSE
                {
                    g_ptr_array_add(folders, folder.cast());
                } else {
                    g_object_unref(folder.cast());
                }
            }
        }
        folders
    })
}
