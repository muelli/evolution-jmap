// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapDelegatesExtension`: the `EExtension` on `EMailConfigNotebook` that adds
//! the Delegates page to the account editor, for JMAP accounts only.
//!
//! [`crate::page_extension`] has the account check, for all pages.

use std::ffi::CStr;

use eds_sys::ESource;
use evo_sys::EMailConfigPage;

use crate::delegates::page;
use crate::page_extension::{AccountPage, PageExtensionObject};

/// The Delegates page of the account editor.
pub struct Delegates;

/// The registered `JmapDelegatesExtension` type.
pub type JmapDelegatesExtension = PageExtensionObject<Delegates>;

impl AccountPage for Delegates {
    const TYPE_NAME: &'static CStr = c"JmapDelegatesExtension";
    const LOG_NAME: &'static str = "delegates";

    unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
        // SAFETY: the contract of this method.
        unsafe { page::create(connect_source) }
    }
}
