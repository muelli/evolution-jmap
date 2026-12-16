// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapVacationExtension`: the `EExtension` on `EMailConfigNotebook` that adds
//! the vacation page to the account editor, for JMAP accounts only.
//!
//! [`crate::page_extension`] has the account check, for all pages.

use std::ffi::CStr;

use eds_sys::ESource;
use evo_sys::EMailConfigPage;

use crate::page_extension::{AccountPage, PageExtensionObject};
use crate::vacation::page;

/// The vacation page of the account editor.
pub struct Vacation;

/// The registered `JmapVacationExtension` type.
pub type JmapVacationExtension = PageExtensionObject<Vacation>;

impl AccountPage for Vacation {
    const TYPE_NAME: &'static CStr = c"JmapVacationExtension";
    const LOG_NAME: &'static str = "vacation";

    unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
        // SAFETY: the contract of this method.
        unsafe { page::create(connect_source) }
    }
}
