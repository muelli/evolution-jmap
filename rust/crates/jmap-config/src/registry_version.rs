// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The version of the registry module: a custom `ESourceExtension`,
//! `[JMAP Registry Module]` in the keyfile of an account source.
//!
//! After an upgrade, the registry keeps the old module until it exits. The
//! registry writes its [`version::STRING`] here, and Evolution reads it to
//! compare it with its own. The registry sends the account source to each
//! client, so this needs no new channel. Only a property with
//! `E_SOURCE_PARAM_SETTING` gets to the clients, so it is a setting.

use std::ffi::CStr;

use eds_sys::ESource;
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};
use jmap_backend_core::version;

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Registry Module";

/// The property that holds the version string. The keyfile key is `Version`.
pub const PROPERTY_VERSION: &CStr = c"version";

/// The version as a [`Setting`]: one string property, `version`.
pub struct RegistryVersion;

impl Setting for RegistryVersion {
    const TYPE_NAME: &'static CStr = c"JmapRegistryVersionExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = PROPERTY_VERSION;
    type Value = String;
}

/// The registered extension type of [`RegistryVersion`].
pub type Extension = SettingExtension<RegistryVersion>;

/// Registers [`Extension`], or finds the existing registration.
///
/// The registry and Evolution call this at module load. [`read`] and
/// [`write_if_changed`] also call it.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<RegistryVersion>();
}

/// Returns the version that the registry module wrote to `source`, or `None`
/// if it wrote none. A read does not add the extension to the source.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn read(source: *mut ESource) -> Option<String> {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<RegistryVersion>(source) }.filter(|text| !text.is_empty())
}

/// Writes [`version::STRING`] to `source`. Returns `true` if the value changed.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn record(source: *mut ESource) -> bool {
    // SAFETY: `source` is valid by the contract.
    unsafe { write_if_changed(source, version::STRING) }
}

/// Writes `version` to `source` if the source holds a different value.
/// Returns `true` if it wrote.
///
/// Each write emits `notify`, and the registry then saves the source and sends
/// it to each client. Thus the same value is not written again.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write_if_changed(source: *mut ESource, version: &str) -> bool {
    // SAFETY: `source` is valid by the contract.
    if unsafe { read(source) }.as_deref() == Some(version) {
        return false;
    }
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::write::<RegistryVersion>(source, version.to_owned()) };
    true
}
