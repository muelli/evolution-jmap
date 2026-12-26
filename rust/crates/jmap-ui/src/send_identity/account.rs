// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The JMAP account and the sender address of a composer.

use std::ffi::{CString, c_char};
use std::ptr;

use eds_sys::{
    E_SOURCE_EXTENSION_MAIL_IDENTITY, E_SOURCE_EXTENSION_MAIL_SUBMISSION,
    E_SOURCE_EXTENSION_MAIL_TRANSPORT, ESource, ESourceBackend, ESourceMailIdentity,
    ESourceMailSubmission, ESourceRegistry, e_source_backend_dup_backend_name, e_source_dup_parent,
    e_source_mail_identity_dup_address, e_source_mail_submission_dup_transport_uid,
    e_source_registry_ref_source,
};
use evo_sys::{
    E_COMPOSER_HEADER_FROM, EComposerHeaderTable, e_composer_from_header_get_override_visible,
    e_composer_header_get_registry, e_composer_header_table_dup_identity_uid,
    e_composer_header_table_get_from_address, e_composer_header_table_get_header,
    e_msg_composer_get_header_table,
};
use glib_sys::{GFALSE, g_free};
use gobject_sys::{GObject, g_object_unref};
use jmap_backend_core::BACKEND_NAME;
use jmap_backend_core::marshal::{extension_if_present, read_string, take_string};

/// The registry of the From header, or NULL.
///
/// # Safety
///
/// `table` must be the live header table of a composer.
unsafe fn registry_of(table: *mut EComposerHeaderTable) -> *mut ESourceRegistry {
    // SAFETY: the table is live. The header and the registry belong to it.
    unsafe {
        let from_header = e_composer_header_table_get_header(table, E_COMPOSER_HEADER_FROM);
        if from_header.is_null() {
            ptr::null_mut()
        } else {
            e_composer_header_get_registry(from_header)
        }
    }
}

/// The address that `composer` writes into From, or into Resent-From for a
/// redirect. `build_message_headers` of `e-msg-composer.c` has the same order:
/// the text of the user, then the alias, then the address of the account.
///
/// # Safety
///
/// `composer` must be a live composer, on the main loop.
pub(crate) unsafe fn from_address(composer: *mut GObject) -> Option<String> {
    let filled = |address: Option<String>| {
        address
            .map(|address| address.trim().to_owned())
            .filter(|address| !address.is_empty())
    };
    // SAFETY: the composer is live. The table, the header and the registry
    // belong to it. The code frees each copy and releases the source.
    unsafe {
        let table = e_msg_composer_get_header_table(composer.cast());
        let from_header = e_composer_header_table_get_header(table, E_COMPOSER_HEADER_FROM);
        if from_header.is_null() {
            return None;
        }
        if e_composer_from_header_get_override_visible(from_header.cast()) != GFALSE
            && let Some(typed) =
                filled(read_string(e_composer_header_table_get_from_address(table)))
        {
            return Some(typed);
        }

        let mut alias_name: *mut c_char = ptr::null_mut();
        let mut alias_address: *mut c_char = ptr::null_mut();
        let uid =
            e_composer_header_table_dup_identity_uid(table, &mut alias_name, &mut alias_address);
        g_free(alias_name.cast());
        let alias = filled(take_string(alias_address));
        let uid = take_string(uid);
        if alias.is_some() {
            return alias;
        }

        let uid = CString::new(uid?).ok()?;
        let registry = registry_of(table);
        if registry.is_null() {
            return None;
        }
        let identity = e_source_registry_ref_source(registry, uid.as_ptr());
        if identity.is_null() {
            return None;
        }
        let address =
            extension_if_present::<ESourceMailIdentity>(identity, E_SOURCE_EXTENSION_MAIL_IDENTITY)
                .and_then(|extension| take_string(e_source_mail_identity_dup_address(extension)));
        g_object_unref(identity.cast());
        filled(address)
    }
}

/// The source to connect as, if the From identity of `composer` sends through
/// a JMAP transport. The result is an owned reference to the collection of the
/// transport, or to the transport if it has no collection.
///
/// # Safety
///
/// `composer` must be a live composer, on the main loop.
pub(crate) unsafe fn jmap_connect_source(composer: *mut GObject) -> Option<*mut ESource> {
    // SAFETY: the composer is live. The code releases each reference that it
    // takes, except the reference for the caller. The registry, the header,
    // and the table belong to the composer (borrowed).
    unsafe {
        let table = e_msg_composer_get_header_table(composer.cast());
        let registry = registry_of(table);
        let identity_uid = {
            // The alias out-parameters tell which alias the From line shows.
            // The gate needs only the account.
            let raw =
                e_composer_header_table_dup_identity_uid(table, ptr::null_mut(), ptr::null_mut());
            let uid = read_string(raw);
            g_free(raw.cast());
            uid
        };
        let (Some(identity_uid), false) = (identity_uid, registry.is_null()) else {
            return None;
        };

        let identity_uid = CString::new(identity_uid).unwrap_or_default();
        let identity = e_source_registry_ref_source(registry, identity_uid.as_ptr());
        let transport = transport_of(registry, identity);
        if !identity.is_null() {
            g_object_unref(identity.cast());
        }
        let transport = transport?;

        let is_jmap =
            extension_if_present::<ESourceBackend>(transport, E_SOURCE_EXTENSION_MAIL_TRANSPORT)
                .and_then(|backend| take_string(e_source_backend_dup_backend_name(backend)))
                .as_deref()
                == BACKEND_NAME.to_str().ok();
        if !is_jmap {
            g_object_unref(transport.cast());
            return None;
        }

        // The connection configuration is on the collection, if one exists.
        let parent = take_string(e_source_dup_parent(transport))
            .and_then(|uid| CString::new(uid).ok())
            .map(|uid| e_source_registry_ref_source(registry, uid.as_ptr()))
            .filter(|source| !source.is_null());
        Some(match parent {
            Some(parent) => {
                g_object_unref(transport.cast());
                parent
            }
            None => transport,
        })
    }
}

/// The transport source of the identity, as an owned reference: the
/// `[Mail Submission] TransportUid` step of the evolution-ews chain.
///
/// # Safety
///
/// `registry` must be a live registry; `identity` must be NULL or a live
/// source.
unsafe fn transport_of(
    registry: *mut ESourceRegistry,
    identity: *mut ESource,
) -> Option<*mut ESource> {
    if identity.is_null() {
        return None;
    }
    // SAFETY: the identity source is live, and the extension belongs to it.
    // The copy of the string belongs to this function.
    let transport_uid = unsafe {
        extension_if_present::<ESourceMailSubmission>(identity, E_SOURCE_EXTENSION_MAIL_SUBMISSION)
            .and_then(|submission| {
                take_string(e_source_mail_submission_dup_transport_uid(submission))
            })
    }?;
    let transport_uid = CString::new(transport_uid).ok()?;
    // SAFETY: the contract makes the registry live; the caller owns the
    // reference.
    let transport = unsafe { e_source_registry_ref_source(registry, transport_uid.as_ptr()) };
    (!transport.is_null()).then_some(transport)
}
