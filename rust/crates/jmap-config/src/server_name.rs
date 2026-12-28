// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The name that the server gave a collection at the last fan-out: a custom
//! `ESourceExtension`, `[JMAP Server Name]` in the keyfile of a child source.
//!
//! The account lets the user rename an address book or a calendar, and the new
//! name stays local. Each fan-out writes the server name onto the child. A
//! display name that differs from the stored server name is the name of the
//! user, so the fan-out keeps it. Evolution writes the whole source back after
//! a rename, so both processes register this type at module load.

use std::ffi::CStr;

use eds_sys::ESource;
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Server Name";

/// The property that holds the name. The keyfile key is `Name`.
pub const PROPERTY_NAME: &CStr = c"name";

/// The server name as a [`Setting`]: one string property, `name`.
pub struct ServerName;

impl Setting for ServerName {
    const TYPE_NAME: &'static CStr = c"JmapServerNameExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = PROPERTY_NAME;
    type Value = String;
}

/// The registered extension type of [`ServerName`].
pub type Extension = SettingExtension<ServerName>;

/// Registers [`Extension`], or finds the existing registration.
///
/// The module load of each process that parses a JMAP child source must call
/// this. [`read`] and [`write()`] also call it.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<ServerName>();
}

/// Returns the stored server name of `source`, or `None` if no fan-out stored
/// one. A read does not add the extension to the source.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn read(source: *mut ESource) -> Option<String> {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<ServerName>(source) }
}

/// Stores `name` as the server name of `source`.
///
/// The same name again does nothing. A write emits `notify`, and the registry
/// then writes the `.source` file and sends the source to each client.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write(source: *mut ESource, name: &str) {
    // SAFETY: `source` is valid by the contract.
    unsafe {
        if read(source).as_deref() != Some(name) {
            setting_extension::write::<ServerName>(source, name.to_owned());
        }
    }
}
