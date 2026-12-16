// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapSharingExtension`: the `EExtension` on `EMailConfigNotebook` that adds
//! the Sharing page to the account editor, for JMAP accounts only.
//!
//! [`crate::page_extension`] has the account check, for all pages.

use std::ffi::CStr;

use eds_sys::ESource;
use evo_sys::EMailConfigPage;

use crate::page_extension::{AccountPage, PageExtensionObject};
use crate::sharing::page;

/// The Sharing page of the account editor.
pub struct Sharing;

/// The registered `JmapSharingExtension` type.
pub type JmapSharingExtension = PageExtensionObject<Sharing>;

impl AccountPage for Sharing {
    const TYPE_NAME: &'static CStr = c"JmapSharingExtension";
    const LOG_NAME: &'static str = "sharing";

    unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
        // SAFETY: the contract of this method.
        unsafe { page::create(connect_source) }
    }
}

#[cfg(test)]
mod tests {
    use eds_sys::{EExtensionClass, e_extension_get_type};
    use evo_sys::e_mail_config_notebook_get_type;
    use gobject_sys::{g_type_class_ref, g_type_class_unref, g_type_is_a};
    use jmap_backend_core::subclass::register_static;

    use super::JmapSharingExtension;

    #[test]
    fn sharing_extension_registers_and_targets_mail_config_notebook() {
        let gtype = register_static::<JmapSharingExtension>();
        assert_ne!(gtype, 0);
        // SAFETY: registered GTypes and balanced class ref/unref.
        unsafe {
            assert_ne!(g_type_is_a(gtype, e_extension_get_type()), 0);
            let class = g_type_class_ref(gtype).cast::<EExtensionClass>();
            assert!(!class.is_null());
            assert_eq!((*class).extensible_type, e_mail_config_notebook_get_type());
            g_type_class_unref(class.cast());
        }
    }
}
