// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writes the sender addresses of the server into the alias list of the mail
//! account: `[Mail Identity] Aliases`, which Evolution offers in the From line
//! of the composer and compares with the attendees of an invitation.
//!
//! [`jmap_collection_sync::aliases`] makes the decision. Each fan-out calls
//! this, so a new identity shows after the next refresh of the account.
//!
//! An identity that sends through a different server stays as it is: the
//! identities of this server say nothing about that one.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    CamelInternetAddress, E_SOURCE_EXTENSION_MAIL_IDENTITY, E_SOURCE_EXTENSION_MAIL_SUBMISSION,
    E_SOURCE_EXTENSION_MAIL_TRANSPORT, ESource, ESourceMailIdentity, ESourceMailSubmission,
    camel_address_decode, camel_internet_address_encode_address, camel_internet_address_get,
    camel_internet_address_new, e_source_get_uid, e_source_mail_identity_dup_address,
    e_source_mail_identity_dup_aliases, e_source_mail_identity_get_type,
    e_source_mail_identity_set_aliases, e_source_mail_submission_dup_transport_uid,
    e_source_mail_submission_get_type, e_source_mail_transport_get_type,
};
use jmap_backend_core::marshal::{extension_if_present, read_string, take_string};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::source::ascii_address;
use jmap_collection_sync::aliases::{Alias, update};
use jmap_config::added_aliases;
use jmap_proto::mail::Identity;

use crate::mail_child::jmap_kind_of;

/// Brings the alias list of each identity in `mail_sources` up to date with
/// `identities`, the answer of the server. Returns the number of changed
/// sources.
///
/// # Safety
///
/// Each of `mail_sources` must be a valid `ESource`.
pub unsafe fn sync_aliases(mail_sources: &[*mut ESource], identities: &[Identity]) -> usize {
    // SAFETY: no arguments. The lookups below find only registered types.
    unsafe {
        e_source_mail_identity_get_type();
        e_source_mail_submission_get_type();
        e_source_mail_transport_get_type();
    }
    // SAFETY: valid sources by the contract. The uid is `(transfer none)`.
    let transports: Vec<String> = unsafe {
        mail_sources
            .iter()
            .filter(|source| jmap_kind_of(**source, &[E_SOURCE_EXTENSION_MAIL_TRANSPORT]).is_some())
            .filter_map(|source| read_string(e_source_get_uid(*source)))
            .collect()
    };
    mail_sources
        .iter()
        // SAFETY: valid sources by the contract.
        .filter(|source| unsafe { sync_one(**source, &transports, identities) } == Some(true))
        .count()
}

/// [`sync_aliases`] for one source. `None` for a source that is not an
/// identity of one of `transports`, or that has no list to work with.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
unsafe fn sync_one(
    source: *mut ESource,
    transports: &[String],
    identities: &[Identity],
) -> Option<bool> {
    // SAFETY: a valid source by the contract, and the types of the two
    // extension names. The `dup_` getters give copies.
    unsafe {
        let identity =
            extension_if_present::<ESourceMailIdentity>(source, E_SOURCE_EXTENSION_MAIL_IDENTITY)?;
        let submission = extension_if_present::<ESourceMailSubmission>(
            source,
            E_SOURCE_EXTENSION_MAIL_SUBMISSION,
        )?;
        let transport = take_string(e_source_mail_submission_dup_transport_uid(submission))?;
        if !transports.contains(&transport) {
            return None;
        }
        // Without its own address, that address would become an alias.
        let own = take_string(e_source_mail_identity_dup_address(identity))
            .filter(|address| !address.trim().is_empty())?;
        let list = take_string(e_source_mail_identity_dup_aliases(identity)).unwrap_or_default();
        let aliases = decode(&list)?;
        let added = decode(&added_aliases::read(source))?;
        let Some(new) = update(
            own.trim(),
            &aliases,
            &added,
            identities,
            as_read,
            ascii_address,
        ) else {
            return Some(false);
        };
        let added = match encode(&new.added)? {
            Some(list) => list.into_string().ok()?,
            None => String::new(),
        };
        if new.aliases != aliases {
            let list = encode(&new.aliases)?;
            let list = list.as_deref().map_or(ptr::null(), CStr::as_ptr);
            e_source_mail_identity_set_aliases(identity, list);
        }
        added_aliases::write(source, added);
        Some(true)
    }
}

/// `alias` as Camel reads it back from the list. `None` if Camel reads another
/// address: `a@@example.com` even makes the whole list unreadable.
fn as_read(alias: &Alias) -> Option<Alias> {
    let read = |alias: &Alias| {
        let list = encode(std::slice::from_ref(alias))??.into_string().ok()?;
        match decode(&list)?.as_slice() {
            [read] if read.address == alias.address => Some(read.clone()),
            _ => None,
        }
    };
    let first = read(alias)?;
    (read(&first)? == first).then_some(first)
}

/// The entries of an `Aliases` value. `None` for a value that Camel cannot
/// read: a new value would then drop entries of the user.
fn decode(list: &str) -> Option<Vec<Alias>> {
    if list.trim().is_empty() {
        return Some(Vec::new());
    }
    let list = CString::new(list).ok()?;
    // SAFETY: a new address object, released by `Owned`. The names and the
    // addresses belong to the object, and `read_string` copies them.
    unsafe {
        let addresses = Owned::<CamelInternetAddress>::from_raw(camel_internet_address_new())?;
        let count = camel_address_decode(addresses.as_ptr().cast(), list.as_ptr());
        let mut aliases = Vec::new();
        for index in 0..count {
            let (mut name, mut address) = (ptr::null(), ptr::null());
            camel_internet_address_get(addresses.as_ptr(), index, &mut name, &mut address);
            aliases.push(Alias {
                name: read_string(name).unwrap_or_default(),
                address: read_string(address)?,
            });
        }
        (!aliases.is_empty()).then_some(aliases)
    }
}

/// The `Aliases` value of `aliases`, as the account editor of Evolution writes
/// it. `Some(None)` for an empty list, `None` for an entry with a NUL.
#[allow(clippy::option_option)]
fn encode(aliases: &[Alias]) -> Option<Option<CString>> {
    let mut entries = Vec::new();
    for alias in aliases {
        let name = CString::new(alias.name.as_str()).ok()?;
        let address = CString::new(alias.address.as_str()).ok()?;
        // SAFETY: NUL-terminated strings; the first argument is an unused
        // out-parameter. The result is `(transfer full)`.
        entries.push(unsafe {
            take_string(camel_internet_address_encode_address(
                ptr::null_mut(),
                name.as_ptr(),
                address.as_ptr(),
            ))
        }?);
    }
    if entries.is_empty() {
        return Some(None);
    }
    CString::new(entries.join(", ")).ok().map(Some)
}
