// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The colour that the server gave a calendar at the last fan-out: a custom
//! `ESourceExtension`, `[JMAP Server Color]` in the keyfile of a child source.
//!
//! If the source has a different colour, the user changed it, and possibly the
//! server does not have it yet. The calendar backend reads this after a restart,
//! and sends the colour. The fan-out reads it, and keeps the colour of the user.
//! For a calendar with no colour on the server, this is the first local colour.
//! Evolution writes the whole source back after a colour change, so each process
//! that reads the source registers this type at module load.

use std::ffi::CStr;

use eds_sys::ESource;
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Server Color";

/// The property that holds the colour. The keyfile key is `Color`.
pub const PROPERTY_COLOR: &CStr = c"color";

/// The server colour as a [`Setting`]: one string property, `color`.
pub struct ServerColor;

impl Setting for ServerColor {
    const TYPE_NAME: &'static CStr = c"JmapServerColorExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = PROPERTY_COLOR;
    type Value = String;
}

/// The registered extension type of [`ServerColor`].
pub type Extension = SettingExtension<ServerColor>;

/// Registers [`Extension`], or finds the existing registration.
///
/// The module load of each process that parses a JMAP child source must call
/// this. [`read`] and [`write()`] also call it.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<ServerColor>();
}

/// Returns the stored server colour of `source`, or `None` if no fan-out stored
/// one. A read does not add the extension to the source.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn read(source: *mut ESource) -> Option<String> {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<ServerColor>(source) }
}

/// Stores `color` as the server colour of `source`.
///
/// The same colour again does nothing. A write emits `notify`, and the registry
/// then writes the `.source` file and sends the source to each client.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write(source: *mut ESource, color: &str) {
    // SAFETY: `source` is valid by the contract.
    unsafe {
        if read(source).as_deref() != Some(color) {
            setting_extension::write::<ServerColor>(source, color.to_owned());
        }
    }
}
