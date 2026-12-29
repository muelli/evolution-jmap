// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The mark of a shared collection that the server no longer gives to this user:
//! a custom `ESourceExtension`, `[JMAP Ended Share]` in the keyfile of a child
//! source.
//!
//! The registry removes such a child, but not while its cache has a change that is
//! not on the server. It then stores the time here. Evolution reads it to tell the
//! user why the collection still shows. The mark must stay after a restart of the
//! registry, because the user must be able to remove the child also offline.

use std::ffi::CStr;

use eds_sys::{ESource, e_source_get_extension};
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Ended Share";

/// The property that holds the time when the registry first kept the child: seconds
/// since the Unix epoch, or zero for no mark. The keyfile key is `Since`.
pub const PROPERTY_SINCE: &CStr = c"since";

/// The mark as a [`Setting`]: one int64 property, `since`.
pub struct EndedShare;

impl Setting for EndedShare {
    const TYPE_NAME: &'static CStr = c"JmapEndedShareExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = PROPERTY_SINCE;
    type Value = i64;
}

/// The registered extension type of [`EndedShare`].
pub type Extension = SettingExtension<EndedShare>;

/// Registers [`Extension`], or finds the existing registration.
///
/// The module load of each process that parses a JMAP child source must call
/// this. [`read`] and [`write()`] also call it.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<EndedShare>();
}

/// Returns the time of the mark on `source`, or `None` for a source with no mark.
/// A read does not add the extension to the source.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn read(source: *mut ESource) -> Option<i64> {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<EndedShare>(source) }.filter(|since| *since > 0)
}

/// Adds the extension to the copy of `source` in this process.
///
/// An `ESource` of a client emits `changed` only for a property of an extension
/// that it has. Without this call, Evolution gets the mark but no signal.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn watch(source: *mut ESource) {
    ensure_registered();
    // SAFETY: `source` is valid by the contract, and the name is that of a registered type.
    unsafe { e_source_get_extension(source, EXTENSION_NAME.as_ptr()) };
}

/// Marks `source` with the time `since`. `None` removes the mark. A source with no
/// mark does not change then, and does not get the extension.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write(source: *mut ESource, since: Option<i64>) {
    // SAFETY: `source` is valid by the contract.
    unsafe {
        if since.is_some() || read(source).is_some() {
            setting_extension::write::<EndedShare>(source, since.unwrap_or(0));
        }
    }
}
