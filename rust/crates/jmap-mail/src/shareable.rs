// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `jmap-shareable-folders` property of the store.
//!
//! The share menu of the configuration module reads this property. That
//! module links its own copy of this crate, which can come from another
//! build than the loaded provider. Thus the menu must not read the Rust
//! fields of the store. A GObject property with C types is the boundary.
//!
//! The value is a GVariant of type `a{ss}`: the Camel path of each shareable
//! folder and its mailbox id. It is NULL when the store has no folder
//! listing. The read makes no request.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::CamelStore;
use glib_sys::{
    GVariant, g_variant_new_array, g_variant_new_dict_entry, g_variant_new_string,
    g_variant_type_free, g_variant_type_new,
};
use gobject_sys::{
    G_PARAM_READABLE, GObject, GObjectClass, GParamSpec, GValue, g_object_class_install_property,
    g_param_spec_variant, g_value_take_variant,
};
use jmap_backend_core::trampoline::guard;
use jmap_mail_sync::FolderTree;

use crate::store::JmapStore;

/// The name of the property.
pub const PROPERTY_NAME: &CStr = c"jmap-shareable-folders";

/// The GVariant type of the value.
pub const VALUE_TYPE: &CStr = c"a{ss}";

/// The only property that this class installs. The parent classes install
/// their properties with their own IDs.
const PROP_SHAREABLE_FOLDERS: u32 = 1;

/// Installs the property and the getter on the store class.
///
/// # Safety
///
/// `class` must be the class of the store type, in its `class_init`.
pub unsafe fn install_property(class: *mut GObjectClass) {
    // SAFETY: the contract of this function. The parameter specification
    // copies the type, so the code frees its own copy. The class takes the
    // floating reference of the specification.
    unsafe {
        (*class).get_property = Some(get_property);
        let value_type = g_variant_type_new(VALUE_TYPE.as_ptr());
        let pspec = g_param_spec_variant(
            PROPERTY_NAME.as_ptr(),
            ptr::null(),
            ptr::null(),
            value_type,
            ptr::null_mut(),
            G_PARAM_READABLE,
        );
        g_variant_type_free(value_type);
        g_object_class_install_property(class, PROP_SHAREABLE_FOLDERS, pspec);
    }
}

/// The getter. GObject calls it only for the property of this class.
unsafe extern "C" fn get_property(
    object: *mut GObject,
    id: u32,
    value: *mut GValue,
    _pspec: *mut GParamSpec,
) {
    guard("CamelJmapStore::get_property", (), || {
        if id != PROP_SHAREABLE_FOLDERS {
            return;
        }
        // SAFETY: GObject calls the getter with a live instance of this class.
        let Some(store) = (unsafe { JmapStore::borrow(object.cast::<CamelStore>()) }) else {
            return;
        };
        let Some(tree) = store.held_folders() else {
            return;
        };
        // SAFETY: `value` holds a variant. It takes the new reference.
        unsafe { g_value_take_variant(value, shareable_folders(&tree)) };
    });
}

/// A new floating `a{ss}` variant of the shareable folders of `tree`.
///
/// A path or an id with a NUL is not a valid C string. It gets no entry.
fn shareable_folders(tree: &FolderTree) -> *mut GVariant {
    let entry_type = c"{ss}";
    // SAFETY: each string is a NUL-terminated UTF-8 copy. Each constructor
    // takes the floating references of its children. The array copies the
    // child type, so the code frees its own copy after the call.
    unsafe {
        let mut entries: Vec<*mut GVariant> = tree
            .shareable()
            .filter_map(|folder| {
                let path = CString::new(folder.path.as_str()).ok()?;
                let id = CString::new(folder.id.as_str()).ok()?;
                Some(g_variant_new_dict_entry(
                    g_variant_new_string(path.as_ptr()),
                    g_variant_new_string(id.as_ptr()),
                ))
            })
            .collect();
        let child_type = g_variant_type_new(entry_type.as_ptr());
        let array = g_variant_new_array(child_type, entries.as_mut_ptr(), entries.len());
        g_variant_type_free(child_type);
        array
    }
}
