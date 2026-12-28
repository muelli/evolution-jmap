// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The reason why a deferred collection delete failed: a custom
//! `ESourceExtension`, `[JMAP Delete Refused]` in the keyfile of a child source.
//!
//! The destroy goes out after the undo window, so no call of Evolution waits for
//! its answer. The registry shows the collection again and stores the reason
//! here. Evolution shows the reason once and removes it. If Evolution does not
//! run, the reason waits in the `.source` file.

use std::ffi::CStr;

use eds_sys::ESource;
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Delete Refused";

/// The property that holds the reason, or an empty string. The keyfile key is
/// `Reason`.
pub const PROPERTY_REASON: &CStr = c"reason";

/// The reason as a [`Setting`]: one string property, `reason`.
pub struct DeleteRefused;

impl Setting for DeleteRefused {
    const TYPE_NAME: &'static CStr = c"JmapDeleteRefusedExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = PROPERTY_REASON;
    type Value = String;
}

/// The registered extension type of [`DeleteRefused`].
pub type Extension = SettingExtension<DeleteRefused>;

/// Registers [`Extension`], or finds the existing registration.
///
/// The module load of each process that parses a JMAP child source must call
/// this. [`read`] and [`write()`] also call it.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<DeleteRefused>();
}

/// Returns the reason on `source`, or `None` if no refused delete waits for the
/// user. A read does not add the extension to the source.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn read(source: *mut ESource) -> Option<String> {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<DeleteRefused>(source) }.filter(|reason| !reason.is_empty())
}

/// Stores `reason` on `source`. `None` removes it. A source with no reason does
/// not change, and does not get the extension.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write(source: *mut ESource, reason: Option<&str>) {
    // SAFETY: `source` is valid by the contract.
    unsafe {
        if reason.is_some() || read(source).is_some() {
            let reason = reason.unwrap_or_default().to_owned();
            setting_extension::write::<DeleteRefused>(source, reason);
        }
    }
}
