// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! `JmapSharingExtension`: the `EExtension` on `EMailConfigNotebook` that adds
//! the Sharing page to the account editor for JMAP accounts.

use std::ffi::CStr;

use eds_sys::{
    E_SOURCE_EXTENSION_MAIL_ACCOUNT, EExtension, ESourceBackend, e_extension_get_extensible,
    e_source_backend_get_backend_name,
};
use evo_sys::{
    EMailConfigNotebook, e_mail_config_notebook_add_page,
    e_mail_config_notebook_get_account_source, e_mail_config_notebook_get_collection_source,
    e_mail_config_notebook_get_type,
};
use glib_sys::GType;
use jmap_backend_core::BACKEND_NAME;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::marshal::{extension_if_present, read_string};

use crate::sharing::page;

/// The Sharing page of the account editor.
pub struct Sharing;

/// The registered `JmapSharingExtension` type.
pub type JmapSharingExtension = ExtensionObject<Sharing>;

impl Extension for Sharing {
    const TYPE_NAME: &'static CStr = c"JmapSharingExtension";
    const EXTENSIBLE_NAME: &'static CStr = c"EMailConfigNotebook";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_mail_config_notebook_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the contract of this method.
        unsafe { constructed(extension) }
    }
}

/// Checks the account and adds the Sharing page for JMAP accounts.
unsafe fn constructed(extension: *mut EExtension) {
    unsafe {
        // SAFETY: `extension` is live. The extensible is the notebook of this
        // extension, and it stays alive during this call.
        let notebook: *mut EMailConfigNotebook = e_extension_get_extensible(extension).cast();
        let account_source = e_mail_config_notebook_get_account_source(notebook);
        if account_source.is_null() {
            return;
        }

        // SAFETY: the notebook owns this live source.
        let backend_name =
            extension_if_present::<ESourceBackend>(account_source, E_SOURCE_EXTENSION_MAIL_ACCOUNT)
                .and_then(|backend| read_string(e_source_backend_get_backend_name(backend)));
        if backend_name.as_deref() != BACKEND_NAME.to_str().ok() {
            return;
        }

        let collection_source = e_mail_config_notebook_get_collection_source(notebook);
        let connect_source = if collection_source.is_null() {
            account_source
        } else {
            collection_source
        };

        tracing::trace!("adding the sharing page to a JMAP account editor");
        // SAFETY: the source is valid, because the notebook owns it.
        let page = page::create(connect_source);
        if !page.is_null() {
            e_mail_config_notebook_add_page(notebook, page);
        }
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
