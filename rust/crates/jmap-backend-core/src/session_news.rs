// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Asks the account to read a new session when a response gives a new
//! session state.
//!
//! A share changes the session state of the sharee (RFC 8620 §2), and every
//! API response carries that state. The server sends no push for a share. Only
//! a new session document shows the shared account, and only the collection
//! backend of the account reads one, in `evolution-source-registry`. An address
//! book or calendar backend runs in a factory process. Thus it asks the
//! registry with `e_source_registry_refresh_backend_sync`, and the registry
//! server runs a populate of the account. That populate logs in again and
//! reads the new session.

use std::ptr;

use eds_sys::{
    EBackend, ESourceRegistry, e_source_get_parent, e_source_registry_refresh_backend_sync,
};
use glib_sys::{GError, GFALSE, g_error_free};
use jmap_client::Client;

use crate::marshal::read_string;
use crate::source::backend_source;

/// What one call of [`notice`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The session state did not change since the last call.
    Quiet,
    /// The state changed, but the backend has no account to ask: no source,
    /// or a source with no parent collection.
    NoAccount,
    /// The state changed, but the backend has no registry.
    NoRegistry,
    /// The registry accepted the request for the account with this uid.
    Asked(String),
    /// The registry refused the request, with this message.
    Failed(String),
}

/// Asks the registry to populate the account of `backend` when `client` saw a
/// new session state.
///
/// `registry` gives the `ESourceRegistry` of the backend, transfer none. It
/// runs only when the state changed and the backend has a source.
///
/// # Safety
///
/// `backend` must satisfy the contract of [`backend_source`]. `registry` must
/// give NULL or a live `ESourceRegistry`.
pub unsafe fn notice(
    backend: *mut EBackend,
    client: &Client,
    registry: impl FnOnce() -> *mut ESourceRegistry,
) -> Notice {
    let Some(state) = client.take_new_session_state() else {
        return Notice::Quiet;
    };
    tracing::debug!(
        session_state = state.as_str(),
        "the session state changed; the account can have new shared accounts"
    );
    // SAFETY: the contract above. The source and its parent uid are transfer
    // none, and live while the backend is.
    let account = unsafe {
        let source = backend_source(backend);
        if source.is_null() {
            None
        } else {
            read_string(e_source_get_parent(source))
        }
    };
    let Some(account) = account else {
        tracing::debug!("no account source to populate again");
        return Notice::NoAccount;
    };
    let registry = registry();
    if registry.is_null() {
        tracing::debug!(account, "no source registry to ask for a populate");
        return Notice::NoRegistry;
    }
    let uid = std::ffi::CString::new(account.as_str()).unwrap_or_default();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live registry by the contract above, a NUL-terminated uid, no
    // cancellable, and a NULL `GError` slot. A failed call sets the `GError`,
    // which this block frees.
    let refused = unsafe {
        if e_source_registry_refresh_backend_sync(
            registry,
            uid.as_ptr(),
            ptr::null_mut(),
            &mut error,
        ) == GFALSE
        {
            let message = error
                .as_ref()
                .and_then(|e| read_string(e.message))
                .unwrap_or_default();
            if !error.is_null() {
                g_error_free(error);
            }
            Some(message)
        } else {
            None
        }
    };
    if let Some(message) = refused {
        tracing::debug!(
            account,
            message,
            "the registry did not populate the account"
        );
        return Notice::Failed(message);
    }
    tracing::debug!(account, "asked the registry to populate the account");
    Notice::Asked(account)
}
