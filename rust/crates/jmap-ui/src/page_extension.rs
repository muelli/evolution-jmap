// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `EExtension` on `EMailConfigNotebook` that adds one page to the account
//! editor, for JMAP accounts only.
//!
//! Each page of the account editor (Vacation Responder, Server Filters,
//! Delegates, Sharing) implements [`AccountPage`]. Its extension type is
//! [`PageExtensionObject`] of that page.
//!
//! The structure is the same as `JmapConfigLookup` (jmap-config), which
//! copies `e-webdav-config-lookup.c`. `class_init` writes `extensible_type`.
//! `constructed` does the work, because the extensible object is available
//! there, and the notebook already knows its sources.
//!
//! The gate is level 1 only (the backend name of the account source). This
//! is the only check that a dialog callback can do synchronously. The
//! asynchronous load of each page finds out if the *server* offers the
//! capability of the page.

use std::ffi::CStr;
use std::marker::PhantomData;

use eds_sys::{
    E_SOURCE_EXTENSION_MAIL_ACCOUNT, EExtension, ESource, ESourceBackend,
    e_extension_get_extensible, e_source_backend_get_backend_name,
};
use evo_sys::{
    EMailConfigNotebook, EMailConfigPage, e_mail_config_notebook_add_page,
    e_mail_config_notebook_get_account_source, e_mail_config_notebook_get_collection_source,
    e_mail_config_notebook_get_type,
};
use glib_sys::GType;
use jmap_backend_core::BACKEND_NAME;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::marshal::{extension_if_present, read_string};

/// A page that the account editor of a JMAP account shows.
pub trait AccountPage: 'static {
    /// The name of the registered extension type.
    const TYPE_NAME: &'static CStr;
    /// The name of the page in the trace log.
    const LOG_NAME: &'static str;

    /// Makes the page for the account of `connect_source`. Returns NULL if
    /// the page cannot be made.
    ///
    /// # Safety
    ///
    /// `connect_source` must be a valid `ESource`. Call on the main loop.
    unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage;
}

/// The extension that adds the page `P`.
pub struct PageExtension<P>(PhantomData<fn() -> P>);

/// The registered extension type that adds the page `P`.
pub type PageExtensionObject<P> = ExtensionObject<PageExtension<P>>;

impl<P: AccountPage> Extension for PageExtension<P> {
    const TYPE_NAME: &'static CStr = P::TYPE_NAME;
    const EXTENSIBLE_NAME: &'static CStr = c"EMailConfigNotebook";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_mail_config_notebook_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the contract of this method.
        unsafe { add_page::<P>(extension) }
    }
}

/// Checks the account and adds the page `P`.
///
/// # Safety
///
/// `extension` must be a live extension of an `EMailConfigNotebook`.
unsafe fn add_page<P: AccountPage>(extension: *mut EExtension) {
    unsafe {
        // SAFETY: `extension` is live. The extensible is the notebook of this
        // extension, and it stays alive during this call. The cast is the
        // same as E_MAIL_CONFIG_NOTEBOOK() in C.
        let notebook: *mut EMailConfigNotebook = e_extension_get_extensible(extension).cast();
        let account_source = e_mail_config_notebook_get_account_source(notebook);
        if account_source.is_null() {
            return;
        }

        // Level 1: is this a JMAP account? The editor writes the provider
        // protocol as `[Mail Account] BackendName=jmap`.
        // SAFETY: the notebook owns this live source. The source owns the
        // extension and its string.
        let backend_name =
            extension_if_present::<ESourceBackend>(account_source, E_SOURCE_EXTENSION_MAIL_ACCOUNT)
                .and_then(|backend| read_string(e_source_backend_get_backend_name(backend)));
        if backend_name.as_deref() != BACKEND_NAME.to_str().ok() {
            return;
        }

        // A JMAP account keeps [Authentication] and [Security] on the
        // collection source. A mail account without a collection keeps them
        // on the account source.
        let collection_source = e_mail_config_notebook_get_collection_source(notebook);
        let connect_source = if collection_source.is_null() {
            account_source
        } else {
            collection_source
        };

        tracing::trace!(
            page = P::LOG_NAME,
            "adding a page to a JMAP account's editor"
        );
        // SAFETY: the source is valid, because the notebook owns it.
        let page = P::create(connect_source);
        if !page.is_null() {
            e_mail_config_notebook_add_page(notebook, page);
        }
    }
}
