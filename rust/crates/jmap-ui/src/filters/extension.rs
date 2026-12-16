// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapFiltersExtension`: the `EExtension` on `EMailConfigNotebook` that adds
//! the Server Filters page to the account editor, for JMAP accounts only.
//!
//! [`crate::page_extension`] has the account check, for all pages.

use std::ffi::CStr;

use eds_sys::ESource;
use evo_sys::EMailConfigPage;

use crate::filters::page;
use crate::page_extension::{AccountPage, PageExtensionObject};

/// The Server Filters page of the account editor.
pub struct Filters;

/// The registered `JmapFiltersExtension` type.
pub type JmapFiltersExtension = PageExtensionObject<Filters>;

impl AccountPage for Filters {
    const TYPE_NAME: &'static CStr = c"JmapFiltersExtension";
    const LOG_NAME: &'static str = "server filters";

    unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
        // SAFETY: the contract of this method.
        unsafe { page::create(connect_source) }
    }
}
