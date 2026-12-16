// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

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
//! The folder option "Copy folder content locally for offline operation" asks
//! the same for one folder. The folder keeps that option in its state file
//! (`folder::state_file`), so a closed folder can have it.
//!
//! A folder that this store opens for the first time does a refresh from the
//! server ([`crate::folders`]). Evolution also calls this vfunc on its main
//! thread, through `camel_offline_store_requires_downsync`, and syncs only if
//! a folder needs it. On that thread the vfunc sends no request, so that the
//! user interface does not wait for the server. It gives the open folders and
//! each closed folder with its own option. It does not apply the account
//! option to closed folders. The sync itself runs on a worker thread.

use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    CAMEL_STORE_FOLDER_NONE, CamelFolder, CamelOfflineFolder, CamelOfflineSettings,
    CamelOfflineStore, CamelOfflineStoreClass, CamelService, CamelStore,
    camel_folder_get_full_name, camel_offline_folder_can_downsync,
    camel_offline_settings_get_stay_synchronized, camel_service_ref_settings,
    camel_store_dup_opened_folders, camel_store_get_folder_sync,
};
use glib_sys::{
    GFALSE, GPtrArray, g_main_context_default, g_main_context_is_owner, g_ptr_array_add,
    g_ptr_array_new,
};
use gobject_sys::g_object_unref;
use jmap_backend_core::trampoline::guard;
use jmap_mail_sync::FolderTree;

use crate::folder::state_file;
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
/// With the account option on, it gives every folder of the account. With
/// the option off, it gives the open folders and each closed folder with its
/// own option on. Only a folder with a state file can have its own option,
/// so a folder with no state file stays closed.
///
/// The caller unrefs each folder and frees the array, so the array has no
/// free function and each element is one reference.
unsafe extern "C" fn dup_downsync_folders(offline: *mut CamelOfflineStore) -> *mut GPtrArray {
    let store = offline.cast::<CamelStore>();
    // SAFETY: Camel calls the vfunc with a live store of this class.
    let opened = || unsafe { camel_store_dup_opened_folders(store) };
    guard("dup_downsync_folders", ptr::null_mut(), || {
        // SAFETY: as above.
        let Some(instance) = (unsafe { JmapStore::borrow(store) }) else {
            return opened();
        };
        // SAFETY: no arguments; the call only reads the owner of a context.
        if unsafe { g_main_context_is_owner(g_main_context_default()) } != GFALSE {
            // No request on this thread. A connected store opens a folder of
            // its held tree with no request, if the folder was open before.
            // A folder with a state file was open before.
            if !instance.is_connected() {
                return opened();
            }
            let Some(tree) = instance.held_folders() else {
                return opened();
            };
            // SAFETY: as above.
            return unsafe { open_and_own_option(store, &tree) };
        }
        let Ok(tree) = instance.folders(0) else {
            return opened();
        };

        // SAFETY: as above. The settings of this class are `JmapSettings`,
        // which derive from `CamelOfflineSettings`.
        if unsafe { stays_synchronized(store) } {
            // SAFETY: a new array with no free function, as the caller expects.
            let folders = unsafe { g_ptr_array_new() };
            for info in tree.iter() {
                // SAFETY: a live store of this class and the array from above.
                unsafe { add_if_downsync(store, folders, &info.path) };
            }
            return folders;
        }
        // SAFETY: as above.
        unsafe { open_and_own_option(store, &tree) }
    })
}

/// The open folders, and each closed folder of `tree` with its own option on.
///
/// Only a folder with a state file can have its own option, so this function
/// opens no folder without a state file.
///
/// # Safety
///
/// `store` must be a live store of this class.
unsafe fn open_and_own_option(store: *mut CamelStore, tree: &FolderTree) -> *mut GPtrArray {
    // SAFETY: the contract above.
    let folders = unsafe { camel_store_dup_opened_folders(store) };
    if folders.is_null() {
        return folders;
    }
    // SAFETY: the array from above. Each element is a live folder, and its
    // full name is a NUL-terminated string that the folder owns.
    let open: HashSet<String> = unsafe {
        (0..(*folders).len)
            .map(|index| {
                let folder: *mut CamelFolder = (*folders).pdata.add(index as usize).read().cast();
                CStr::from_ptr(camel_folder_get_full_name(folder))
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    };
    for info in tree.iter() {
        if open.contains(&info.path) {
            continue;
        }
        // SAFETY: the contract above.
        let Some(file) = (unsafe { state_file(store, info) }) else {
            continue;
        };
        let has_state = file
            .to_str()
            .is_ok_and(|file| std::path::Path::new(file).exists());
        if has_state {
            // SAFETY: the contract above, and the array from above.
            unsafe { add_if_downsync(store, folders, &info.path) };
        }
    }
    folders
}

/// Opens the folder at `path` and adds it to `folders` if
/// `camel_offline_folder_can_downsync` accepts it.
///
/// # Safety
///
/// `store` must be a live store of this class, and `folders` an array with
/// no free function that takes one reference for each element.
unsafe fn add_if_downsync(store: *mut CamelStore, folders: *mut GPtrArray, path: &str) {
    let Ok(path) = CString::new(path) else {
        return;
    };
    // SAFETY: a live store, a NUL-terminated path alive across the call, and
    // no cancellable and no error. A folder that does not open is not
    // synchronized; the next sync tries it again.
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
        return;
    }
    // SAFETY: a folder of this store, so a `JmapFolder`, which derives from
    // `CamelOfflineFolder`. The array takes the one reference, or it is
    // released here.
    unsafe {
        if camel_offline_folder_can_downsync(folder.cast::<CamelOfflineFolder>()) != GFALSE {
            g_ptr_array_add(folders, folder.cast());
        } else {
            g_object_unref(folder.cast());
        }
    }
}
