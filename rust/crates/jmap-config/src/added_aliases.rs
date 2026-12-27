// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The aliases that the collection backend added to a mail identity: a custom
//! `ESourceExtension`, `[JMAP Aliases]` in the keyfile of the identity.
//!
//! `jmap_collection_sync::aliases` tells what the list is for. Evolution
//! writes the whole source back when the user edits the account, so both
//! processes register this type at module load.

use std::ffi::CStr;

use eds_sys::ESource;
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Aliases";

/// The added entries as a [`Setting`]: one string property, `added`, in the
/// format of `[Mail Identity] Aliases`.
pub struct AddedAliases;

impl Setting for AddedAliases {
    const TYPE_NAME: &'static CStr = c"JmapAddedAliasesExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = c"added";
    type Value = String;
}

/// The registered extension type of [`AddedAliases`].
pub type Extension = SettingExtension<AddedAliases>;

/// Registers [`Extension`], or finds the existing registration.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<AddedAliases>();
}

/// The list that `source` remembers. A read does not add the extension.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn read(source: *mut ESource) -> String {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<AddedAliases>(source) }.unwrap_or_default()
}

/// Stores `list` on `source`.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write(source: *mut ESource, list: String) {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::write::<AddedAliases>(source, list) };
}
