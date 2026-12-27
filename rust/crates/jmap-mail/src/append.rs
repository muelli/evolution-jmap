// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `append_message_sync`: the vfunc that adds a message from outside the
//! account to one of its folders.
//!
//! [`crate::transfer`] moves a message that the account already holds. This
//! module uploads a `CamelMimeMessage` that the server does not have, for
//! example a draft or a dropped `.eml` file. [`MailSync::import_message`] sends
//! the upload and the RFC 8621 §4.8 `Email/import`.
//!
//! [`write_message`] serialises the message with the Camel RFC 5322 writer. A
//! second MIME writer could disagree with Camel, and the server stores the
//! result. The writer is in [`jmap_backend_core::mime`] because sending needs
//! the same bytes. [`Unwritable::into_gerror`] takes the error domain.
//!
//! A connected append adds no summary row: a row made from only a uid has no
//! subject, sender or date. The message appears at the next listing.
//!
//! The append does not write to [`crate::cache`]. RFC 8621 §4.8 lets a server
//! repair an imported message, so the local bytes can differ from the stored
//! message.
//!
//! [`Client::upload_blob`] refuses a message larger than `maxSizeUpload`
//! (RFC 8620 §6.1) before the upload. The [`Error::TooLarge`] arrives as a
//! [`StoreError::Client`] in `CAMEL_FOLDER_ERROR`, because the account is not
//! broken.
//!
//! ## Offline
//!
//! With no connection, `queue_append` builds a row right away instead of
//! waiting for a listing that offline has none of: a saved draft or a dropped
//! `.eml` file must show up in the folder, not vanish until the account comes
//! back. `message_info::new_pending_append_row` builds the row from the
//! message's own headers, [`crate::pending_append_cache::PendingAppendCache`]
//! keeps the bytes `Email/import` has not seen yet, and
//! `message_info::set_pending_append` marks the row with the destination
//! mailbox. [`crate::summary::adopt_origin`] replaces that mailbox when the
//! account moves to a different server. `replay_append` is the reconnect walk
//! that uploads a pending append, called from `synchronize.rs`'s own
//! `synchronize_sync`.
//! `queue_append` saves the summary at once. A `CamelOfflineStore` stops the
//! automatic save of Camel while it is offline, so a crash would lose the draft.
//!
//! A pending append that is too large for the server ([`Error::TooLarge`], or
//! [`StoreError::MessageTooLarge`] when only the server knows the limit) stays in the folder, because it is the only copy of the message. It does not
//! fail the synchronise, or no later synchronise of the folder could succeed.
//! `announce_too_large` tells the user, who can copy or delete the message.
//! Any other refusal keeps the row queued and fails the synchronise. Bytes that
//! do not read keep the row queued. A row with no bytes leaves at the next refresh,
//! and the user gets an alert.
//!
//! [`Error::TooLarge`]: jmap_client::Error::TooLarge
//! [`Client::upload_blob`]: jmap_client::Client::upload_blob
//!
//! [`MailSync::import_message`]: jmap_mail_sync::MailSync::import_message

use std::ffi::{CStr, CString, c_int};
use std::ptr;

use eds_sys::{
    CAMEL_FOLDER_ERROR_INVALID, CAMEL_MESSAGE_DELETED, CamelFolder, CamelFolderClass,
    CamelFolderSummary, CamelMessageInfo, CamelMimeMessage, camel_folder_changed,
    camel_folder_error_quark, camel_folder_get_folder_summary, camel_folder_get_full_name,
    camel_folder_summary_add, camel_folder_summary_get, camel_folder_summary_save,
    camel_message_info_clone, camel_message_info_get_date_received, camel_message_info_get_flags,
    camel_message_info_get_subject, camel_message_info_property_lock,
    camel_message_info_property_unlock, camel_message_info_set_dirty,
    camel_message_info_set_folder_flagged, camel_message_info_set_uid,
};
use gio_sys::GCancellable;
use glib_sys::{
    GError, GFALSE, GTRUE, g_clear_error, g_format_size, g_free, g_strdup, gboolean, gchar,
};
use jmap_backend_core::cancel::observe;
use jmap_backend_core::error::{fail_bool, set_raw_gerror};
use jmap_backend_core::i18n::translate_with;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard_bool;
use jmap_client::Error;
use jmap_mail_sync::Keywords;
use jmap_proto::Id;

use crate::changes::Changes;
use crate::connect::StoreError;
use crate::failures::warn_user;
use crate::folder::{JmapFolder, parent_store, settle_place};
use crate::message_info::{
    clear_pending_write, drop_pending_filing, junk_click, new_pending_append_row, pending_append,
    row_keywords, server_keywords, set_junk_click, set_pending_append, set_server_keywords,
    synthetic_uid,
};
use crate::pending_append_cache::Unreadable;
use crate::summary::clear_summary_state;
use jmap_backend_core::mime::{Unwritable, write_message};

/// Installs the folder's append vfunc on a class whose first member is a
/// `CamelFolderClass`.
///
/// # Safety
///
/// `class` must point at an initialised class struct that starts with a
/// `CamelFolderClass`. All descendants of `CamelFolder` agree with this.
pub unsafe fn install_vfuncs(class: *mut CamelFolderClass) {
    // SAFETY: the contract above.
    let vfuncs = unsafe { &mut *class };
    vfuncs.append_message_sync = Some(append_message_sync);
}

/// Uploads one message and puts it in the mailbox of this folder.
///
/// Returns `TRUE` and sets `appended_uid` on success, or `FALSE` and sets the
/// error. The uid is the server's new id, which the folder lists the message by.
unsafe extern "C" fn append_message_sync(
    folder: *mut CamelFolder,
    message: *mut CamelMimeMessage,
    info: *mut CamelMessageInfo,
    appended_uid: *mut *mut gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Camel's contract for the vfunc: a valid instance of ours, a live
    // message, an info that is NULL or a live row, and out-parameters that are
    // NULL or writable.
    unsafe {
        guard_bool("append_message_sync", error, || {
            // SAFETY: Camel keeps its cancellable alive for the duration of the
            // call, so it outlives this observation. The observation lets Stop
            // cancel the requests below.
            let _cancel = observe(cancellable);

            // Write the message before the store is found: this failure is not
            // the fault of the account.
            //
            // SAFETY: the vfunc contract (this block's contract) keeps the
            // message live.
            let source = match write_message(message) {
                Ok(source) => source,
                Err(failure) => return unwritable(error, failure),
            };

            // The source row gives the flags and the arrival date, which the
            // message does not contain. Camel declares `info` nullable.
            let keywords = match info.is_null() {
                true => Keywords::default(),
                false => row_keywords(info),
            };
            let received_at = received_at(info);

            let settled = settle_place(folder);
            let jmap_folder = JmapFolder::borrow(folder);
            let Some(mailbox) = jmap_folder.and_then(JmapFolder::mailbox) else {
                return fail_bool(
                    error,
                    &StoreError::NoFolder(name_of(folder)),
                    StoreError::to_gerror,
                );
            };
            let owner = jmap_folder.and_then(JmapFolder::owner);
            match settled {
                Ok(()) => {}
                // The id is not valid on this server. The queue gets the new
                // id when the folder settles.
                Err(StoreError::Disconnected) => {
                    return queue_append(
                        folder,
                        message,
                        &source,
                        info,
                        mailbox,
                        appended_uid,
                        error,
                    );
                }
                Err(problem) => return fail_bool(error, &problem, StoreError::to_gerror),
            }

            let Some(store) = parent_store(folder) else {
                return fail_bool(error, &StoreError::Disconnected, StoreError::to_gerror);
            };

            // Refuse from the last listing. Otherwise a read-only shared mailbox
            // accepts the upload, and RFC 8621 §4.8 `Email/import` then rejects it.
            if store.may_add_items(&mailbox, owner.as_ref()) == Some(false) {
                return fail_bool(
                    error,
                    &StoreError::NoPermission(name_of(folder)),
                    StoreError::to_gerror,
                );
            }

            let _append = store.append_started();
            // The upload takes `source` by value, so a failed attempt gives it
            // back no other way than a clone kept for the offline path below.
            match store.import_message(
                &mailbox,
                owner.as_ref(),
                source.clone(),
                &keywords,
                received_at,
            ) {
                Ok(uid) => {
                    report(appended_uid, &uid);
                    GTRUE
                }
                Err(StoreError::Disconnected) => {
                    queue_append(folder, message, &source, info, mailbox, appended_uid, error)
                }
                Err(problem) => match store.find_unanswered_import(
                    &mailbox,
                    owner.as_ref(),
                    &source,
                    received_at,
                    &problem,
                ) {
                    Some(uid) => {
                        tracing::info!(uid = uid.as_str(), %problem, "an import with no answer landed");
                        report(appended_uid, &uid);
                        GTRUE
                    }
                    None => fail_bool(error, &problem, StoreError::to_gerror),
                },
            }
        })
    }
}

/// Keeps an append that could not reach the server because the account is
/// offline: builds a local row for `message` and stores `source` until a
/// later claim uploads it, instead of failing the call.
///
/// Returns `TRUE` and sets `appended_uid` to the row's synthetic uid, the
/// same contract as a landed append, so Camel and the user see the append as
/// done. Returns `FALSE` only if the queue itself cannot be built (the folder
/// has no summary or no byte store, or the write to disk fails): an append
/// this provider cannot even remember locally must not claim to have
/// succeeded.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`, `message` at the live
/// `CamelMimeMessage` whose serialised bytes are `source`, and `info` at NULL
/// or a live row (Camel declares the vfunc's own row argument nullable).
unsafe fn queue_append(
    folder: *mut CamelFolder,
    message: *mut CamelMimeMessage,
    source: &[u8],
    info: *mut CamelMessageInfo,
    mailbox: Id,
    appended_uid: *mut *mut gchar,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: the contract above.
    let summary = unsafe { camel_folder_get_folder_summary(folder) };
    if summary.is_null() {
        // SAFETY: `error` meets `fail_bool`'s contract by this function's own.
        return unsafe {
            fail_bool(
                error,
                &StoreError::NoFolder(name_of(folder)),
                StoreError::to_gerror,
            )
        };
    }
    // SAFETY: the contract above.
    let cache = unsafe { JmapFolder::borrow(folder) }.and_then(JmapFolder::pending_append_cache);
    let Some(cache) = cache else {
        // SAFETY: as above.
        return unsafe { fail_bool(error, &StoreError::Disconnected, StoreError::to_gerror) };
    };

    let uid = synthetic_uid();
    if !cache.store(&uid, source) {
        // SAFETY: as above.
        return unsafe { fail_bool(error, &StoreError::Disconnected, StoreError::to_gerror) };
    }

    let keywords = match info.is_null() {
        true => Keywords::default(),
        // SAFETY: `info` is not NULL here, so it is a live row by the contract above.
        false => unsafe { row_keywords(info) },
    };
    // SAFETY: as above.
    let received_at = unsafe { received_at(info) };

    // SAFETY: `summary` and `message` are live by the contract above.
    let row = unsafe {
        Owned::from_raw(new_pending_append_row(
            summary,
            message,
            &uid,
            &keywords,
            received_at,
            mailbox,
        ))
    };
    let Some(row) = row else {
        cache.remove(&uid);
        // SAFETY: as above.
        return unsafe { fail_bool(error, &StoreError::Disconnected, StoreError::to_gerror) };
    };

    // SAFETY: `summary` is live, and `row` is the row this call just built
    // for it. `force_keep_uid` is TRUE: the uid is this row's own synthetic
    // one, not one the summary's own counter would hand out. `add` marks the
    // row `CAMEL_MESSAGE_FOLDER_FLAGGED`, which must stay set: it is what
    // tells Camel's own generic reconnect flush, on top of this crate's own
    // `crate::synchronize` walk, that this folder has unsent work at all.
    // `crate::synchronize::push_row` already checks `pending_append` first
    // and skips such a row outright, so the keyword-diff walk never reads
    // this uid as a server id.
    unsafe {
        camel_folder_summary_add(summary, row.as_ptr(), GTRUE);
        // Write the row to disk now. Evolution does not save after a draft
        // save, so a crash before the next save loses the draft.
        save(summary);
    }

    let mut changes = Changes::new();
    changes.add(&uid);
    // SAFETY: a live folder, and a change info this call owns for the call.
    // `report` needs only a writable or NULL out-parameter, which this
    // function's own contract (Camel's vfunc contract, via its one caller)
    // gives it.
    unsafe {
        camel_folder_changed(folder, changes.as_ptr());
        report(appended_uid, &Id::new(uid));
    }
    GTRUE
}

/// What [`replay_append`] did with one row.
pub(crate) enum Replayed {
    /// The row has no append to send, or the append still waits.
    Nothing,
    /// The message is on the server, under this uid.
    Landed(CString),
    /// The message is too large for the server. Its row and its bytes stay.
    TooLarge {
        refusal: StoreError,
        /// Whether the user does not know it yet: this is the first refusal, or
        /// the row lost a queued move or copy.
        news: bool,
    },
}

/// Tells the user that the message `uid` stays on this computer only, because
/// `refusal` says that it is too large.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn announce_too_large(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    refusal: &StoreError,
) {
    let limit = match refusal {
        StoreError::Client(Error::TooLarge { limit, .. }) => Some(*limit),
        _ => None,
    };
    let text = |subject: &str, folder: &str| {
        let Some(limit) = limit else {
            return translate_with(
                // TRANSLATORS: shown for a message that the user saved into a folder while offline. %1$s is the subject of the message, %2$s is the name of the folder.
                c"The message “%1$s” in the folder “%2$s” is too large for the server. The message is only on this computer.",
                &[subject, folder],
            );
        };
        // SAFETY: `g_format_size` gives a new string, and this frees it.
        let size = unsafe {
            let size = g_format_size(limit);
            let copy = read_string(size).unwrap_or_default();
            g_free(size.cast());
            copy
        };
        translate_with(
            // TRANSLATORS: shown for a message that the user saved into a folder while offline. %1$s is the subject of the message, %2$s is the name of the folder and %3$s is a size such as "50.0 MB".
            c"The message “%1$s” in the folder “%2$s” is too large for the server, which accepts at most %3$s. The message is only on this computer.",
            &[subject, folder, &size],
        )
    };
    // SAFETY: the contract above.
    unsafe {
        if let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) {
            warn_about(folder, info.as_ptr(), text);
        }
    }
}

/// Shows the user the `text` for the subject of the row `info` and the name of
/// the folder. A message that the user deleted needs no alert.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `info` at one of its rows.
unsafe fn warn_about(
    folder: *mut CamelFolder,
    info: *mut CamelMessageInfo,
    text: impl FnOnce(&str, &str) -> String,
) {
    // SAFETY: the contract above. The lock is recursive and keeps the subject
    // for the copy.
    unsafe {
        if camel_message_info_get_flags(info) & CAMEL_MESSAGE_DELETED != 0 {
            return;
        }
        camel_message_info_property_lock(info);
        let subject = read_string(camel_message_info_get_subject(info));
        camel_message_info_property_unlock(info);
        let text = text(&subject.unwrap_or_default(), &name_of(folder));
        warn_user(folder, &text);
    }
}

/// Completes an append that [`queue_append`] could not send while offline,
/// for one row of the work list [`crate::synchronize::synchronize_sync`]
/// walks.
///
/// Returns [`Replayed::Landed`] if the append landed: the caller must replace the row
/// in the folder's summary, under that uid in place of the synthetic one
/// this row used while offline, and report both in the next `changed`
/// signal. The replacement row is already built and added to `summary` by
/// this function; only the old row's removal is left to the caller, the same
/// division [`crate::transfer::replay_filing`] uses for a landed move.
/// Returns [`Replayed::Nothing`] if there is nothing to replay: no pending
/// append, or still offline (the same rule that `replay_filing` uses).
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn replay_append(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> Result<Replayed, StoreError> {
    // SAFETY: the contract above. `Owned` releases the row's reference when it
    // drops at the end of this function.
    let Some(info) = (unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) })
    else {
        return Ok(Replayed::Nothing);
    };
    // SAFETY: `info` is a live row while this function holds its reference.
    let Some(append) = (unsafe { pending_append(info.as_ptr()) }) else {
        return Ok(Replayed::Nothing);
    };
    let Ok(text) = uid.to_str() else {
        return Ok(Replayed::Nothing);
    };
    // SAFETY: the contract above.
    let jmap_folder = unsafe { JmapFolder::borrow(folder) };
    let cache = jmap_folder.and_then(JmapFolder::pending_append_cache);
    let Some(cache) = cache else {
        return Err(StoreError::Disconnected);
    };
    let owner = jmap_folder.and_then(JmapFolder::owner);
    // SAFETY: `folder` is live by the contract above.
    let store = unsafe { parent_store(folder) };
    if let Some(refusal) = store.and_then(|store| store.still_too_large(text)) {
        // SAFETY: `info` is the live row.
        let news = unsafe { drop_pending_filing(info.as_ptr()) };
        return Ok(Replayed::TooLarge { refusal, news });
    }
    let source = match cache.load(text) {
        Ok(Some(source)) => source,
        Ok(None) => {
            // A crash after the upload, or a damaged cache directory. A retry
            // cannot help. No delta names the local uid, so forget the state:
            // the next refresh lists the mailbox in full and removes the row.
            tracing::warn!(uid = text, "a queued append has no bytes, it gave up");
            // SAFETY: `info` is still the live row, and `summary` is live.
            unsafe {
                set_pending_append(info.as_ptr(), None);
                clear_pending_write(info.as_ptr());
                clear_summary_state(summary);
                // A queued move hides the row, and the user did not delete it.
                drop_pending_filing(info.as_ptr());
                warn_about(folder, info.as_ptr(), |subject, folder| {
                    translate_with(
                        // TRANSLATORS: shown for a message that the user saved into a folder while offline. %1$s is the subject of the message, %2$s is the name of the folder.
                        c"The content of the message “%1$s” is not on this computer any more, so it cannot go to the server. If the folder “%2$s” does not show the message after the next refresh, the message is lost.",
                        &[subject, folder],
                    )
                });
            }
            return Ok(Replayed::Nothing);
        }
        Err(Unreadable(reason)) => {
            // These bytes are the only copy of the message. The row keeps its
            // marks, so the next synchronise tries again.
            tracing::warn!(uid = text, reason, "a queued append did not read, it waits");
            return Ok(Replayed::Nothing);
        }
    };

    let size = source.len() as u64;
    // SAFETY: `info` is still the live row.
    let (keywords, recv) = unsafe { (row_keywords(info.as_ptr()), received_at(info.as_ptr())) };

    let result = match store {
        Some(store) => {
            // The caller settled the folder, and the id in the row can be from another server.
            let mailbox = jmap_folder.and_then(JmapFolder::mailbox);
            let mailbox = mailbox.as_ref().unwrap_or(append.mailbox());
            match store.find_queued_import(mailbox, owner.as_ref(), &source, recv) {
                Ok(Some(earlier)) => Ok(earlier),
                Ok(None) => {
                    // The answer of this import can get lost. A later walk then
                    // finds the message, and needs the keywords that it has.
                    // That walk can be in the next process, so save them.
                    // SAFETY: `info` is still the live row of the live summary.
                    unsafe {
                        if server_keywords(info.as_ptr()).as_ref() != Some(&keywords) {
                            set_server_keywords(info.as_ptr(), keywords.clone());
                            camel_message_info_set_dirty(info.as_ptr(), GTRUE);
                            save(summary);
                        }
                    }
                    store.import_message(mailbox, owner.as_ref(), source, &keywords, recv)
                }
                Err(problem) => Err(problem),
            }
        }
        None => Err(StoreError::Disconnected),
    };
    let new_uid = match result {
        Ok(new_uid) => new_uid,
        Err(StoreError::Disconnected) => {
            // Still offline. Keep the mark, as `replay_filing` does for a
            // filing. `push_row` skips a pending-append row (see its guard).
            // SAFETY: `info` is still the live row.
            unsafe { camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE) };
            return Ok(Replayed::Nothing);
        }
        Err(
            refusal @ (StoreError::Client(Error::TooLarge { .. }) | StoreError::MessageTooLarge),
        ) => {
            tracing::warn!(uid = text, %refusal, "a queued append stays on this computer");
            let first = store.is_some_and(|store| store.note_too_large(text, size, &refusal));
            // A queued move hides the row, and the server gets no message to move.
            // SAFETY: `info` is still the live row.
            let dropped = unsafe { drop_pending_filing(info.as_ptr()) };
            return Ok(Replayed::TooLarge {
                refusal,
                news: first || dropped,
            });
        }
        Err(other) => return Err(other),
    };
    let Ok(new_cstring) = CString::new(new_uid.as_str()) else {
        // Cannot happen for a server-chosen id; defensive only.
        return Ok(Replayed::Nothing);
    };

    // The server already has the message now. Build its replacement row:
    // `clone` copies every column this provider's own override and Camel's
    // base class keep, so the message keeps the subject, sender and date
    // this provider already extracted when it built the synthetic row.
    //
    // SAFETY: `info` and `summary` are both live.
    let copy = unsafe { Owned::from_raw(camel_message_info_clone(info.as_ptr(), summary)) };
    let Some(copy) = copy else {
        // The upload cannot be retried (the server already has it), so
        // forget the pending append; the next ordinary refresh lists the
        // message at its new uid instead.
        cache.remove(text);
        // SAFETY: `info` is still the live row.
        unsafe {
            set_pending_append(info.as_ptr(), None);
            clear_pending_write(info.as_ptr());
        }
        return Ok(Replayed::Nothing);
    };
    // The bytes go before the save. A crash between the two must not leave a row
    // that uploads the message again.
    cache.remove(text);
    // SAFETY: `copy` is a row this function owns until `camel_folder_
    // summary_add` below gives the summary its own reference.
    unsafe {
        camel_message_info_set_uid(copy.as_ptr(), new_cstring.as_ptr());
        set_pending_append(copy.as_ptr(), None);
        // The upload sends the junk keyword, but the click still moves the message.
        set_junk_click(copy.as_ptr(), junk_click(info.as_ptr()));
        // `add` marks the row, and the walk then sends each keyword change that
        // the import did not carry.
        camel_folder_summary_add(summary, copy.as_ptr(), GTRUE);
        // Only this row knows a queued filing and a keyword change. The caller
        // sends them next, and a crash before that must not lose them.
        save(summary);
        // The caller removes the local row. If its delete on disk fails, the
        // row stays, and a listing removes only a row with no pending append.
        set_pending_append(info.as_ptr(), None);
    }
    Ok(Replayed::Landed(new_cstring))
}

/// Writes the changed rows of `summary` to disk. A failure is only logged,
/// because the rows in memory are still correct.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn save(summary: *mut CamelFolderSummary) {
    let mut failure: *mut GError = ptr::null_mut();
    // SAFETY: the contract above, and an out-parameter that is NULL.
    unsafe {
        if camel_folder_summary_save(summary, &mut failure) == GFALSE {
            tracing::warn!(
                error = %crate::cache::describe(failure),
                "could not save the summary for a queued append"
            );
        }
        g_clear_error(&mut failure);
    }
}

/// Sets the error for a message that the Camel writer cannot write, and returns
/// `FALSE`.
///
/// The Camel error passes through unchanged, as in [`crate::message`]. The
/// domain and code apply only to a failure that has no error. The code is
/// `CAMEL_FOLDER_ERROR_INVALID`: a service error makes Evolution think the
/// account is unusable.
///
/// # Safety
///
/// `error` must meet [`set_raw_gerror`]'s contract.
unsafe fn unwritable(error: *mut *mut GError, failure: Unwritable) -> gboolean {
    // SAFETY: no arguments, and the quark registers itself.
    let quark = unsafe { camel_folder_error_quark() };
    // SAFETY: `into_gerror` gives an owned GError. The contract of this
    // function makes `error` meet the contract of `set_raw_gerror`.
    unsafe {
        set_raw_gerror(
            error,
            failure.into_gerror(quark, CAMEL_FOLDER_ERROR_INVALID as c_int),
        )
    };
    GFALSE
}

/// The arrival date from the row, for the `receivedAt` of `Email/import`.
///
/// Zero means "no date" in a `CamelMessageInfo`, so it gives `None`. Then the
/// server uses its RFC 8621 §4.8 default. An `Email` is immutable (RFC 8621
/// §4.1), so a wrong date at the epoch stays permanently.
///
/// Other values pass through. A negative value is a valid pre-1970 `UTCDate`.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
unsafe fn received_at(info: *mut CamelMessageInfo) -> Option<i64> {
    if info.is_null() {
        return None;
    }
    // SAFETY: the contract above.
    match unsafe { camel_message_info_get_date_received(info) } {
        0 => None,
        seconds => Some(seconds),
    }
}

/// Gives the caller the uid of the message in this folder.
///
/// The out-parameter is optional, and a NULL means "unknown". A uid with a NUL
/// byte leaves it unset. The message is on the server, so a failure would make
/// Evolution offer to send it again.
///
/// # Safety
///
/// `out` must be NULL or writable.
unsafe fn report(out: *mut *mut gchar, uid: &Id) {
    if out.is_null() {
        return;
    }
    let Ok(text) = CString::new(uid.as_str()) else {
        return;
    };
    // SAFETY: the contract above. The caller frees the copy, as Camel
    // documents for this argument.
    unsafe { *out = g_strdup(text.as_ptr()) };
}

/// The full name of the folder in Camel, for an error message.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn name_of(folder: *mut CamelFolder) -> String {
    // SAFETY: the accessor returns a string that the folder owns and that
    // outlives the call. `read_string` copies it.
    unsafe { read_string(camel_folder_get_full_name(folder)).unwrap_or_default() }
}
