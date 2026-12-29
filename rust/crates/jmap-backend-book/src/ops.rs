// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Implementation bodies for `EBookMetaBackend` vfuncs operating over [`BookSync`].
//! Out-parameters are written and transferred to EDS on success; errors are set on failure.

use std::collections::BTreeSet;

use eds_sys::{
    E_BOOK_CLIENT_ERROR_CONTACT_NOT_FOUND, EConflictResolution, EContact,
    e_book_client_error_create,
};
use glib_sys::{GError, GFALSE, GSList, GTRUE, gboolean, gchar};
use jmap_backend_core::deleted_creates::DeletedCreate;
use jmap_backend_core::error::{
    fail_bool, fail_invalid, invalid_arg_gerror, message_cstring, out_of_sync_gerror, refusal,
    set_raw_gerror,
};
use jmap_backend_core::i18n::translate_with;
pub use jmap_backend_core::marshal::on_conflict;
use jmap_backend_core::marshal::{dup_string, read_string, set_out_string};
use jmap_backend_core::refused_uploads::RefusedSave;
use jmap_book_sync::{
    Base, BookSync, ContactInfo, CreateAttempt, OnConflict, SyncError, edit_base,
};
use jmap_client::Error;
use jmap_proto::State;

use crate::marshal::{self, ListMember};

/// Outcome of a `get_changes` operation.
#[derive(Debug)]
pub enum Outcome {
    /// Changes were calculated and out-parameters populated.
    Reported,
    /// Changes cannot be calculated; caller chains up to full cache diffing.
    ListInstead,
    /// Operation failed; GError set.
    Failed,
}

/// Lists all existing contacts in the address book for `list_existing_sync`.
///
/// `earlier` gives the cached vCard of an id. A card that does not parse on
/// the server keeps that vCard.
///
/// # Safety
///
/// Out-parameters and `error` must be valid pointers per EDS vfunc contracts.
pub unsafe fn list_existing(
    sync: &BookSync,
    earlier: &dyn Fn(&str) -> Option<String>,
    out_new_sync_tag: *mut *mut gchar,
    out_existing_objects: *mut *mut GSList,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let address_book_id = sync.address_book_id().as_str();
    tracing::trace!(account_id, address_book_id, "list_existing vfunc entered");
    tracing::debug!(
        account_id,
        address_book_id,
        "listing existing address book contacts"
    );
    let (state, contacts) = match sync.list_existing_with_earlier(earlier) {
        Ok(listed) => listed,
        Err(failure) => {
            tracing::debug!(
                account_id,
                address_book_id,
                ?failure,
                "listing existing address book contacts failed"
            );
            // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
            return unsafe { fail_bool(error, &failure, to_gerror) };
        }
    };

    tracing::debug!(
        account_id,
        address_book_id,
        state = state.as_str(),
        count = contacts.len(),
        "listed existing address book contacts"
    );

    // SAFETY: Out-parameters satisfy caller contracts. Both allocations are GLib ones transferring ownership to caller.
    // Build outputs into locals first and publish in a single step.
    unsafe {
        let existing_objects =
            (!out_existing_objects.is_null()).then(|| marshal::info_list(&contacts));
        let new_sync_tag = (!out_new_sync_tag.is_null()).then(|| dup_string(state.as_str()));

        if let Some(list) = existing_objects {
            *out_existing_objects = list;
        }
        if let Some(tag) = new_sync_tag {
            *out_new_sync_tag = tag;
        }
    }
    GTRUE
}

/// Computes contact changes since `last_sync_tag` for `get_changes_sync`.
///
/// Returns [`Outcome::ListInstead`] if `last_sync_tag` is absent or the server
/// returns `cannotCalculateChanges` (RFC 8620 §5.2).
///
/// # Safety
///
/// As [`list_existing`], and `last_sync_tag` must be NULL or a valid NUL-terminated string.
#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
pub unsafe fn get_changes(
    sync: &BookSync,
    last_sync_tag: *const gchar,
    out_new_sync_tag: *mut *mut gchar,
    out_repeat: *mut gboolean,
    _out_created_objects: *mut *mut GSList,
    out_modified_objects: *mut *mut GSList,
    out_removed_objects: *mut *mut GSList,
    error: *mut *mut GError,
) -> Outcome {
    let account_id = sync.account_id().as_str();
    let address_book_id = sync.address_book_id().as_str();
    tracing::trace!(account_id, address_book_id, "get_changes vfunc entered");
    // SAFETY: the caller guarantees a valid string or NULL.
    let Some(tag) = (unsafe { read_string(last_sync_tag) }) else {
        tracing::debug!(
            account_id,
            address_book_id,
            "get_changes called with no last_sync_tag; listing address book instead"
        );
        return Outcome::ListInstead;
    };

    tracing::debug!(
        account_id,
        address_book_id,
        last_sync_tag = tag.as_str(),
        "getting address book changes"
    );

    let changes = match sync.get_changes(&State::from(tag)) {
        Ok(changes) => changes,
        Err(failure) if failure.is_cannot_calculate_changes() => {
            tracing::debug!(
                account_id,
                address_book_id,
                "server cannot calculate changes; listing address book instead"
            );
            return Outcome::ListInstead;
        }
        Err(failure) => {
            tracing::debug!(
                account_id,
                address_book_id,
                ?failure,
                "getting address book changes failed"
            );
            // SAFETY: `error` satisfies caller contract.
            unsafe { set_raw_gerror(error, to_gerror(&failure)) };
            return Outcome::Failed;
        }
    };

    tracing::debug!(
        account_id,
        address_book_id,
        new_sync_tag = changes.new_state.as_str(),
        changed_count = changes.changed.len(),
        removed_count = changes.removed.len(),
        "reported address book changes"
    );

    // SAFETY: Out-parameters satisfy caller contracts. Allocations transfer ownership to caller.
    // Build outputs into locals first and publish in a single step.
    unsafe {
        let modified =
            (!out_modified_objects.is_null()).then(|| marshal::info_list(&changes.changed));
        let removed =
            (!out_removed_objects.is_null()).then(|| marshal::removed_info_list(&changes.removed));
        let new_sync_tag =
            (!out_new_sync_tag.is_null()).then(|| dup_string(changes.new_state.as_str()));

        if let Some(list) = modified {
            *out_modified_objects = list;
        }
        if let Some(list) = removed {
            *out_removed_objects = list;
        }
        if let Some(tag) = new_sync_tag {
            *out_new_sync_tag = tag;
        }
        // Paging occurs inside BookSync::get_changes; signal completion to EDS.
        if !out_repeat.is_null() {
            *out_repeat = GFALSE;
        }
    }
    Outcome::Reported
}

/// Loads a contact by UID for `load_contact_sync`.
///
/// The contact carries the stamp of its server version. The new extra keeps the
/// versions of `extra`, the cached one, for an editor that is still open.
///
/// # Safety
///
/// As [`list_existing`], and `uid` and `extra` must be NULL or a valid NUL-terminated string.
pub unsafe fn load_contact(
    sync: &BookSync,
    uid: *const gchar,
    extra: *const gchar,
    out_contact: *mut *mut EContact,
    out_extra: *mut *mut gchar,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let address_book_id = sync.address_book_id().as_str();
    // SAFETY: the caller guarantees a valid string or NULL.
    let Some(uid) = (unsafe { read_string(uid) }) else {
        tracing::debug!(
            account_id,
            address_book_id,
            "contact was asked for without an identifier"
        );
        // SAFETY: `error` satisfies the contract by this function's own.
        return unsafe { fail_invalid(error, "a contact was asked for without an identifier") };
    };

    tracing::debug!(
        account_id,
        address_book_id,
        uid = uid.as_str(),
        "loading contact"
    );

    let info = match sync.load_contact(&uid) {
        Ok(info) => info,
        Err(failure) => {
            tracing::debug!(
                account_id,
                address_book_id,
                uid = uid.as_str(),
                ?failure,
                "loading contact failed"
            );
            // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
            return unsafe { fail_bool(error, &failure, to_gerror) };
        }
    };

    // SAFETY: the caller guarantees a valid string or NULL.
    let previous = unsafe { read_string(extra) };
    // SAFETY: the out-parameters satisfy the contract by this function's own.
    unsafe {
        give_contact(
            sync,
            &info,
            previous.as_deref(),
            out_contact,
            out_extra,
            error,
        )
    }
}

/// Loads the contact that a save just read, for `load_contact_sync`.
///
/// `extra` is the one that the save returned. Its most recent version is the server copy.
/// When `reload` is true (a refresh ran since the save), this tries the server first and
/// falls back to the saved copy on any error other than `NotFound`.
///
/// # Safety
///
/// As [`load_contact`].
pub unsafe fn load_saved_contact(
    sync: &BookSync,
    uid: *const gchar,
    extra: *const gchar,
    reload: bool,
    out_contact: *mut *mut EContact,
    out_extra: *mut *mut gchar,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: the caller guarantees valid strings or NULL.
    let (id, previous) = unsafe { (read_string(uid), read_string(extra)) };
    let saved = previous
        .as_deref()
        .and_then(|previous| edit_base::versions_of(previous).into_iter().next());
    let (Some(id), Some(vcard)) = (id, saved) else {
        // SAFETY: as this function's own contract.
        return unsafe { load_contact(sync, uid, extra, out_contact, out_extra, error) };
    };
    let info = if reload {
        match sync.load_contact(&id) {
            Ok(info) => Ok(info),
            Err(failure @ SyncError::NotFound(_)) => Err(failure),
            Err(failure) => {
                tracing::warn!(
                    uid = id.as_str(),
                    ?failure,
                    "reloading just-saved contact after concurrent refresh failed; using saved copy"
                );
                Ok(ContactInfo {
                    uid: id,
                    revision: edit_base::revision_of(&vcard),
                    vcard,
                })
            }
        }
    } else {
        Ok(ContactInfo {
            uid: id,
            revision: edit_base::revision_of(&vcard),
            vcard,
        })
    };
    // SAFETY: the out-parameters satisfy the contract by this function's own.
    unsafe {
        match info {
            Ok(info) => give_contact(
                sync,
                &info,
                previous.as_deref(),
                out_contact,
                out_extra,
                error,
            ),
            Err(failure) => fail_bool(error, &failure, to_gerror),
        }
    }
}

/// Gives EDS the contact of `info` and its new extra.
///
/// # Safety
///
/// `out_contact`, `out_extra` and `error` must be NULL or valid for one write.
unsafe fn give_contact(
    sync: &BookSync,
    info: &ContactInfo,
    previous: Option<&str>,
    out_contact: *mut *mut EContact,
    out_extra: *mut *mut gchar,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let address_book_id = sync.address_book_id().as_str();
    let uid = &info.uid;
    let contact = marshal::contact_from_vcard(&marshal::stamped(info));
    if contact.is_null() {
        tracing::debug!(
            account_id,
            address_book_id,
            uid = uid.as_str(),
            "contact could not be rendered as a vCard"
        );
        // SAFETY: as above.
        return unsafe {
            fail_invalid(
                error,
                &format!("the contact {uid} could not be rendered as a vCard"),
            )
        };
    }

    tracing::debug!(
        account_id,
        address_book_id,
        uid = uid.as_str(),
        revision = info.revision.as_str(),
        "loaded contact"
    );

    // SAFETY: `out_contact` satisfies caller contract. Reference from contact_from_vcard transfers to caller or is dropped.
    unsafe {
        if out_contact.is_null() {
            marshal::contact_unref(contact);
        } else {
            *out_contact = contact;
        }
        // EDS stores the extra with the contact and gives it back as the base of an edit.
        set_out_string(out_extra, &edit_base::extra(&info.vcard, previous));
    }
    GTRUE
}

/// [`save_contact_as`] with a create that no earlier call tried.
///
/// # Safety
///
/// As [`save_contact_as`].
#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
pub unsafe fn save_contact(
    sync: &BookSync,
    overwrite_existing: gboolean,
    conflict_resolution: EConflictResolution,
    contact: *mut EContact,
    extra: *const gchar,
    out_new_uid: *mut *mut gchar,
    out_new_extra: *mut *mut gchar,
    refused: &mut Option<RefusedSave>,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: the contract of this function.
    unsafe {
        save_contact_as(
            sync,
            overwrite_existing,
            conflict_resolution,
            contact,
            extra,
            out_new_uid,
            out_new_extra,
            &CreateAttempt::first(),
            &BTreeSet::new(),
            refused,
            error,
        )
    }
}

/// Creates or updates a contact for `save_contact_sync`.
///
/// An edit with `extra` (the versions that [`load_contact`] stored) patches only the
/// properties that the user changed since the version that the stamp of the edit
/// names. It resolves a conflict as `conflict_resolution` asks.
///
/// `attempt` tells if an earlier call can have created the contact. `known_members` has the
/// ids of list members that are the right contacts, also with a new name and address.
/// `refused` gets the reason if a later try of the same save gets the same answer.
///
/// # Safety
///
/// As [`list_existing`], `contact` must be NULL or a valid `EContact`, and `extra`
/// must be NULL or a valid NUL-terminated string.
#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
pub unsafe fn save_contact_as(
    sync: &BookSync,
    overwrite_existing: gboolean,
    conflict_resolution: EConflictResolution,
    contact: *mut EContact,
    extra: *const gchar,
    out_new_uid: *mut *mut gchar,
    out_new_extra: *mut *mut gchar,
    attempt: &CreateAttempt,
    known_members: &BTreeSet<String>,
    refused: &mut Option<RefusedSave>,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let address_book_id = sync.address_book_id().as_str();
    tracing::trace!(account_id, address_book_id, "save_contact vfunc entered");
    let is_overwrite = overwrite_existing != GFALSE;

    // SAFETY: the caller guarantees a valid EContact or NULL.
    let Some(stamped) = (unsafe { marshal::vcard_from_contact(contact) }) else {
        tracing::debug!(
            account_id,
            address_book_id,
            "contact to save is not a vCard"
        );
        // SAFETY: `error` satisfies the contract by this function's own.
        return unsafe { fail_invalid(error, "the contact to save is not a vCard") };
    };
    // The stamp never goes to the server.
    let (vcard, stamp) = edit_base::unstamp(&stamped);

    let existing_uid = if !is_overwrite {
        // A create. Local UID is ignored; the server assigns the identifier.
        None
    } else {
        // SAFETY: as above.
        match unsafe { marshal::contact_uid(contact) } {
            Some(uid) => Some(uid),
            // Editing without a UID would duplicate rather than update; report invalid argument.
            None => {
                tracing::debug!(
                    account_id,
                    address_book_id,
                    "contact was edited without an identifier"
                );
                // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
                return unsafe {
                    fail_invalid(error, "a contact was edited without an identifier")
                };
            }
        }
    };

    // SAFETY: the caller guarantees a valid string or NULL.
    let extra = unsafe { read_string(extra) };
    // A create has no base.
    let base_vcard = match &existing_uid {
        Some(uid) => match edit_base::base_for(extra.as_deref(), stamp.as_deref()) {
            Ok(base) => base.map(|base| {
                let sent = edit_base::sent_after(extra.as_deref().unwrap_or_default(), &base);
                sync.version_after(uid, &base, &sent).unwrap_or(base)
            }),
            Err(_) => {
                tracing::debug!(
                    account_id,
                    address_book_id,
                    uid = uid.as_str(),
                    stamp = stamp.as_deref(),
                    "the edited copy names a version that the cache no longer keeps"
                );
                let failure = SyncError::OutOfSync(uid.clone());
                *refused = refused_save(&failure);
                // SAFETY: `error` satisfies the contract by this function's own.
                return unsafe { fail_bool(error, &failure, to_gerror) };
            }
        },
        None => None,
    };
    let base = base_vcard.as_deref().map(|vcard| Base {
        vcard,
        on_conflict: on_conflict(conflict_resolution),
    });

    tracing::debug!(
        account_id,
        address_book_id,
        overwrite_existing = is_overwrite,
        existing_uid = existing_uid.as_deref(),
        has_base = base.is_some(),
        "saving contact"
    );

    let saved = match existing_uid.as_deref() {
        Some(uid) => sync.save_contact_naming(base, &vcard, Some(uid), attempt, known_members),
        None => sync.save_contact_naming(None, &vcard, None, attempt, known_members),
    };
    let info = match saved {
        Ok(info) => info,
        Err(failure) => {
            tracing::debug!(
                account_id,
                address_book_id,
                overwrite_existing = is_overwrite,
                existing_uid = existing_uid.as_deref(),
                ?failure,
                "saving contact failed"
            );
            *refused = refused_save(&failure);
            // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
            return unsafe { fail_bool(error, &failure, to_gerror) };
        }
    };

    tracing::debug!(
        account_id,
        address_book_id,
        uid = info.uid.as_str(),
        revision = info.revision.as_str(),
        "saved contact"
    );

    // SAFETY: the out-parameters satisfy the contract by this function's own, and
    // ownership of the duplicates passes through them.
    unsafe {
        set_out_string(out_new_uid, &info.uid);
        set_out_string(
            out_new_extra,
            &edit_base::extra(&info.vcard, extra.as_deref()),
        );
    }
    GTRUE
}

/// Gives the list `list` on the server the contacts `members` in place of their addresses.
///
/// A member that the user removed stays away.
pub fn name_members(sync: &BookSync, list: &str, members: &[ListMember]) -> Result<(), SyncError> {
    let stored = sync.load_contact(list)?;
    let Some(vcard) = marshal::name_members(&stored.vcard, members) else {
        return Ok(());
    };
    let base = Base {
        vcard: &stored.vcard,
        on_conflict: OnConflict::KeepServer,
    };
    let unique = members.iter().filter(|member| member.is_unique);
    let known = unique.map(|member| member.uid.clone()).collect();
    let attempt = CreateAttempt::first();
    sync.save_contact_naming(Some(base), &vcard, Some(list), &attempt, &known)?;
    Ok(())
}

/// Whether a later try can succeed after `failure`.
pub fn can_succeed_later(failure: &SyncError) -> bool {
    refused_save(failure).is_none()
}

/// Destroys a contact for `remove_contact_sync`.
///
/// `refused` gets the reason if the server refused the removal and a later try cannot succeed.
///
/// # Safety
///
/// As [`list_existing`], and `uid` must be NULL or a valid NUL-terminated string.
pub unsafe fn remove_contact(
    sync: &BookSync,
    uid: *const gchar,
    refused: &mut Option<String>,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let address_book_id = sync.address_book_id().as_str();
    // SAFETY: the caller guarantees a valid string or NULL.
    let raw_uid = unsafe { read_string(uid) };
    tracing::trace!(
        account_id,
        address_book_id,
        uid = raw_uid.as_deref(),
        "remove_contact vfunc entered"
    );
    let Some(uid) = raw_uid else {
        tracing::debug!(
            account_id,
            address_book_id,
            "contact was removed without an identifier"
        );
        // SAFETY: `error` satisfies the contract by this function's own.
        return unsafe { fail_invalid(error, "a contact was removed without an identifier") };
    };

    tracing::debug!(
        account_id,
        address_book_id,
        uid = uid.as_str(),
        "removing contact"
    );

    match sync.remove_contact(&uid) {
        Ok(()) => {
            tracing::debug!(
                account_id,
                address_book_id,
                uid = uid.as_str(),
                "removed contact"
            );
            GTRUE
        }
        Err(failure) => {
            tracing::debug!(
                account_id,
                address_book_id,
                uid = uid.as_str(),
                ?failure,
                "removing contact failed"
            );
            if let SyncError::Client(failure) = &failure {
                *refused = refusal(failure).map(str::to_owned);
            }
            // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
            unsafe { fail_bool(error, &failure, to_gerror) }
        }
    }
}

fn refused_save(failure: &SyncError) -> Option<RefusedSave> {
    let reason = match failure {
        SyncError::NotFound(_) => return Some(RefusedSave::Deleted),
        SyncError::Client(
            Error::Protocol(_) | Error::TooLarge { .. } | Error::RequestTooLarge { .. },
        )
        | SyncError::VCard(_)
        | SyncError::OutOfSync(_) => failure.to_string(),
        SyncError::Client(error) => refusal(error)?.to_owned(),
        SyncError::PhotoTooLarge { photo_octets } => photo_too_large(*photo_octets),
    };
    Some(RefusedSave::Because(reason))
}

/// The message for an offline change of a contact that another client deleted.
pub(crate) fn changed_after_deletion(name: &str) -> String {
    translate_with(
        // TRANSLATORS: shown when the user changed a contact offline, and the contact is no longer on the server. %1$s is the name of the contact.
        c"The contact “%1$s” was deleted on the server, so your change to it was not saved",
        &[name],
    )
}

/// Removes the card with the uid `uid` whose create had no answer, if the server has it.
///
/// Keeps a card whose id is in the address book of the user, by `is_shown`.
/// Gives the reason if the server refused the removal for good. An `Err` can go away later.
pub(crate) fn remove_created(
    sync: &BookSync,
    deleted: &DeletedCreate,
    is_shown: impl Fn(&str) -> bool,
) -> Result<Option<String>, SyncError> {
    let held = if deleted.sent.is_empty() {
        sync.holding(&deleted.uid)
    } else {
        sync.holding_one_of(&deleted.uid, &deleted.sent, &is_shown)
    };
    let removed = held.and_then(|id| match id {
        Some(id) if !is_shown(&id) => sync.remove_contact(&id),
        _ => Ok(()),
    });
    let Err(failure) = removed else {
        return Ok(None);
    };
    match refused_save(&failure) {
        Some(RefusedSave::Deleted) => Ok(None),
        Some(RefusedSave::Because(reason)) => Ok(Some(reason)),
        None => Err(failure),
    }
}

/// The message for a deletion made offline that the server refused with `reason`.
pub(crate) fn removal_refused(name: &str, reason: &str) -> String {
    translate_with(
        // TRANSLATORS: shown when a contact that the user deleted offline is back in the address book. %1$s is the name of the contact and %2$s is the reason from the server.
        c"The server did not delete the contact “%1$s”: %2$s",
        &[name, reason],
    )
}

/// The message for a save made offline that the server refused with `reason`.
pub(crate) fn save_refused(name: &str, reason: &str) -> String {
    translate_with(
        // TRANSLATORS: shown when the server refuses a contact that the user added or changed offline. %1$s is the name of the contact and %2$s is the reason.
        c"The server did not accept the contact “%1$s”, so your change is only on this computer: %2$s",
        &[name, reason],
    )
}

fn photo_too_large(photo_octets: u64) -> String {
    translate_with(
        // TRANSLATORS: shown when a contact could not be saved because of its picture. %1$s is the picture's size, such as "1.2 MB".
        c"The server cannot store a contact with a picture this large (%1$s), so the contact was not saved. Choose a smaller picture and save it again.",
        &[format_size(photo_octets).as_str()],
    )
}

/// Allocates a `GError` for `failure`, mapping `NotFound` to `E_BOOK_CLIENT_ERROR_CONTACT_NOT_FOUND`.
pub fn to_gerror(failure: &SyncError) -> *mut GError {
    match failure {
        SyncError::Client(error) => jmap_backend_core::error::to_gerror(error),
        SyncError::NotFound(_) => {
            let message = message_cstring(&failure.to_string());
            // SAFETY: the code is one of the enum's own values and the message
            // is copied by the call.
            unsafe {
                e_book_client_error_create(E_BOOK_CLIENT_ERROR_CONTACT_NOT_FOUND, message.as_ptr())
            }
        }
        SyncError::OutOfSync(_) => out_of_sync_gerror(&failure.to_string()),
        // Unreadable vCard represents an invalid argument.
        SyncError::VCard(_) => invalid_arg_gerror(&failure.to_string()),
        SyncError::PhotoTooLarge { photo_octets } => {
            invalid_arg_gerror(&photo_too_large(*photo_octets))
        }
    }
}

/// `octets` as the user's desktop states a file size ("1.2 MB"), localised.
fn format_size(octets: u64) -> String {
    // SAFETY: g_format_size takes any value and returns a new, NUL-terminated
    // string that the caller frees with g_free; it is copied out first.
    unsafe {
        let text = glib_sys::g_format_size(octets);
        let size = std::ffi::CStr::from_ptr(text)
            .to_string_lossy()
            .into_owned();
        glib_sys::g_free(text.cast());
        size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_error_that_stays_is_a_refused_save() {
        let because = |failure: SyncError| {
            let text = failure.to_string();
            (failure, Some(RefusedSave::Because(text)))
        };
        let uid = || "C1".to_owned();
        let cases = [
            (SyncError::NotFound(uid()), Some(RefusedSave::Deleted)),
            because(SyncError::OutOfSync(uid())),
            because(SyncError::Client(Error::Protocol("no usable card".into()))),
            because(SyncError::Client(Error::RequestTooLarge {
                size: 2,
                limit: 1,
            })),
            because(SyncError::Client(Error::TooLarge { size: 2, limit: 1 })),
            (SyncError::Client(Error::Transport("reset".into())), None),
            (SyncError::Client(Error::Unreachable("dns".into())), None),
            (SyncError::Client(Error::Cancelled), None),
            (
                SyncError::Client(Error::Http {
                    status: 503,
                    problem: None,
                }),
                None,
            ),
        ];
        for (failure, expected) in cases {
            assert_eq!(refused_save(&failure), expected, "{failure:?}");
        }
    }
}
