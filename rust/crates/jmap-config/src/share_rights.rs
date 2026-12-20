// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether the user may share an address book or calendar: a custom
//! `ESourceExtension`, `[JMAP Share Rights]` in the keyfile of a child source.
//!
//! The registry writes `myRights.mayShare` of the collection here at each
//! fan-out. Evolution reads it to offer "Share…" on the context menu. Thus
//! both processes register this type at module load. Only a property with
//! `E_SOURCE_PARAM_SETTING` gets to the clients, so it is a setting.

use std::ffi::CStr;

use eds_sys::ESource;
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Share Rights";

/// The property that holds the right. The keyfile key is `MayShare`.
pub const PROPERTY_MAY_SHARE: &CStr = c"may-share";

/// The share right as a [`Setting`]: one boolean property, `may-share`.
pub struct ShareRights;

impl Setting for ShareRights {
    const TYPE_NAME: &'static CStr = c"JmapShareRightsExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = PROPERTY_MAY_SHARE;
    type Value = bool;
}

/// The registered extension type of [`ShareRights`].
pub type Extension = SettingExtension<ShareRights>;

/// Registers [`Extension`], or finds the existing registration.
///
/// The module load of each process that parses a JMAP child source must call
/// this. [`may_share`] and [`write()`] also call it.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<ShareRights>();
}

/// Whether the user may share the collection of `source`. A source without
/// the extension gives `true`, as an absent `mayShare` does on the Sharing
/// page. A read does not add the extension to the source.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn may_share(source: *mut ESource) -> bool {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<ShareRights>(source) }.unwrap_or(true)
}

/// Writes `may_share` to `source`.
///
/// A `true` on a source without the extension does nothing, because the
/// absent extension already reads as `true`. Thus a child that the user may
/// share gets no extra keyfile group.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write(source: *mut ESource, may_share: bool) {
    // SAFETY: `source` is valid by the contract.
    if may_share && unsafe { setting_extension::read::<ShareRights>(source) }.is_none() {
        return;
    }
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::write::<ShareRights>(source, may_share) };
}
