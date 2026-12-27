// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The login that a pending delete is for: a custom `ESourceExtension`,
//! `[JMAP Pending Delete Server]` in the keyfile of a child source.
//!
//! A delete can stay pending for days while the server gives no answer. The user
//! can change the server or the user name of the account in that time. The same
//! collection id is then a different collection, so the delete must not go out.

use std::ffi::CStr;

use eds_sys::ESource;
use jmap_backend_core::setting_extension::{self, Setting, SettingExtension};

/// The keyfile group name, and the `extension_name` of `e_source_get_extension`.
pub const EXTENSION_NAME: &CStr = c"JMAP Pending Delete Server";

/// The property that holds the login. The keyfile key is `Login`.
pub const PROPERTY_LOGIN: &CStr = c"login";

/// The login as a [`Setting`]: one string property, `login`.
pub struct PendingDeleteServer;

impl Setting for PendingDeleteServer {
    const TYPE_NAME: &'static CStr = c"JmapPendingDeleteServerExtension";
    const EXTENSION_NAME: &'static CStr = EXTENSION_NAME;
    const PROPERTY: &'static CStr = PROPERTY_LOGIN;
    type Value = String;
}

/// The registered extension type of [`PendingDeleteServer`].
pub type Extension = SettingExtension<PendingDeleteServer>;

/// Registers [`Extension`], or finds the existing registration.
///
/// The module load of each process that parses a JMAP child source must call
/// this. [`read`] and [`write()`] also call it.
pub fn ensure_registered() {
    setting_extension::ensure_registered::<PendingDeleteServer>();
}

/// Returns the stored login of `source`, or `None` if no delete stored one.
/// A read does not add the extension to the source.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn read(source: *mut ESource) -> Option<String> {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::read::<PendingDeleteServer>(source) }
}

/// Stores `login` on `source`.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn write(source: *mut ESource, login: &str) {
    // SAFETY: `source` is valid by the contract.
    unsafe { setting_extension::write::<PendingDeleteServer>(source, login.to_owned()) };
}
