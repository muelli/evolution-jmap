// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `refresh_info_sync`: the vfunc where a folder and the server meet.
//!
//! Four increments have built the two ends of one path without joining them.
//! `jmap-mail-sync` lists a mailbox and knows nothing of Camel;
//! [`crate::message_info`] turns one row of that listing into a
//! `CamelMessageInfo`; [`crate::summary`] reconciles a whole listing against
//! the rows a folder already holds. All three have had to be handed a listing
//! by a test. This is the vfunc Camel calls, and it is where the listing comes
//! from a server.
//!
//! ## Why the folder asks the store
//!
//! A `CamelFolder` has no connection. What it has is the JMAP mailbox id
//! [`crate::folder`] put on it and `camel_folder_get_parent_store`, and the
//! store is where [`crate::service`] left the client — so a refresh is the
//! folder's mailbox id asked of the store's connection, which is
//! [`crate::store::JmapStore::messages`] or [`crate::store::JmapStore::messages_since`]. That is also why
//! the disconnected case reports
//! `CAMEL_SERVICE_ERROR_NOT_CONNECTED` rather than anything about the folder:
//! nothing is wrong with the folder, and that code is what makes Camel connect
//! and ask again instead of showing the account as broken.
//!
//! ## Two answers, not one
//!
//! Rewriting the summary brings a folder that is *about to be opened* up to
//! date. A folder that is already open — Evolution's message list, drawn once
//! and kept — is brought up to date by the `changed` signal and by nothing
//! else, so the second half of this vfunc is emitting it. Emitting it only when
//! there is something to say is not an optimisation: Camel polls a folder on a
//! timer, and a folder that announced a change every time would move the list
//! under the user while they read it.
//!
//! ## Ask what changed, not what is there
//!
//! A refresh is a poll: Camel runs one when the folder is opened and again on a
//! timer for as long as it stays open, and nearly every one of them finds a
//! mailbox nobody has touched. Listing answers that at the price of the whole
//! mailbox — one query and one `Email/get` per page of rows the folder already
//! has — so what this vfunc asks first is [`crate::store::JmapStore::messages_since`], which
//! is one `Email/changes` and, for the usual answer, nothing else at all.
//!
//! The state to ask from is the one the last refresh recorded, and it lives in
//! the summary rather than here because it is a fact about the rows; a folder
//! that has none has never listed this mailbox, and lists. `MessageUpdate`'s
//! three answers are then dispatched below, and which of the two application
//! paths a delta and a listing take is the distinction [`crate::summary`]
//! exists to keep: silence in a listing means a message has left the mailbox,
//! and silence in a delta means nothing was said about it.
//!
//! It is also what fills the `recent` list, which every refresh before this one
//! left empty. Only a delta can honestly say a message *arrived* — it is asked
//! from a state this folder recorded, so a message it names that the folder has
//! no row for reached the mailbox since then — and [`crate::changes`] documents
//! why that matters more than it looks: recent is what runs the user's incoming
//! filters.
//!
//! ## How far behind is too far
//!
//! A folder that has been closed for a fortnight asks a fortnight-old question,
//! and `Email/changes` answers it for the whole *account*: every message anyone
//! touched anywhere, each one an id that has to be fetched before this mailbox
//! can say whether it holds it. Past some size the listing this was avoiding is
//! the cheaper answer, and the size is the mailbox's own — which is why the
//! summary's row count is passed down with the state it was current at. The
//! judgement itself is `jmap-mail-sync`'s, in `catch_up_limit`.
//!
//! That answer is the same for each folder of a mail check, so the check asks
//! one time ([`jmap_mail_sync::MailCheck`]).
//!
//! ## Stopping one
//!
//! A listing of a large mailbox is many round trips where a folder list is one
//! or two, so this is the vfunc whose `cancellable` matters most, and it is
//! [`observe`]d for the length of the call: the user's Stop lands between two
//! requests and the rest are never made. What has already been written to the
//! summary stays written, and the state is only recorded for an update that
//! completed — a refresh stopped half way is a refresh that did not happen, and
//! the next one asks the same question again.

use std::ffi::CStr;
use std::ptr;

use eds_sys::{
    CamelFolder, CamelFolderClass, CamelFolderSummary, camel_folder_changed,
    camel_folder_get_folder_summary, camel_folder_get_full_name, camel_folder_get_parent_store,
    camel_folder_summary_check_uid, camel_folder_summary_save, camel_store_folder_info_stale,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error, gboolean, gpointer};
use gobject_sys::{g_object_get_data, g_object_replace_data};
use jmap_backend_core::cancel::observe;
use jmap_backend_core::error::fail_bool;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::trampoline::guard_bool;
use jmap_mail_sync::{MailCheck, MessageSummary, MessageUpdate};
use jmap_proto::Id;

use crate::changes::Changes;
use crate::connect::StoreError;
use crate::folder::{JmapFolder, parent_store, settle_place};
use crate::folder_info::c_string;
use crate::summary::{
    Adopted, Loaded, Refreshing, adopt_origin, apply_delta, apply_listed_rows, clear_summary_state,
    forget_unlisted, listed_row, load_missed_rows, set_summary_state, summary_rows, summary_state,
    unlisted,
};
use crate::transfer::settled_row;

/// The key of the [`MailCheck`] on a `GCancellable`.
const MAIL_CHECK: &CStr = c"evolution-jmap-mail-check";

/// Installs the folder's own vfuncs on a class whose first member is a
/// `CamelFolderClass`.
///
/// # Safety
///
/// `class` must point at an initialised class struct that leads with a
/// `CamelFolderClass` — which is every descendant of `CamelFolder`.
pub unsafe fn install_vfuncs(class: *mut CamelFolderClass) {
    // SAFETY: the contract above.
    let vfuncs = unsafe { &mut *class };
    vfuncs.refresh_info_sync = Some(refresh_info_sync);
}

/// Asks what the mailbox has done since the folder last looked, and brings the
/// folder in line with the answer — listing it in full when there is no such
/// "since" to ask from.
///
/// `TRUE` for a refresh that happened, `FALSE` with the error set for one that
/// could not — which is Camel's convention and, in particular, is what
/// `camel_folder_refresh_info_sync`'s callers test before they believe the
/// folder.
pub(crate) unsafe extern "C" fn refresh_info_sync(
    folder: *mut CamelFolder,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Camel's contract for the vfunc: a valid instance of ours, and an
    // out-parameter that is NULL or writable and currently NULL.
    unsafe {
        guard_bool("refresh_info_sync", error, || {
            // SAFETY: Camel keeps its cancellable alive for the length of the
            // call, so it outlives this observation — which is what makes
            // every request below here stop when the user presses Stop.
            let _cancel = observe(cancellable);

            if let Err(failure) = settle_place(folder) {
                return fail_bool(error, &failure, StoreError::to_gerror);
            }
            let Some((mailbox, owner, summary)) = target(folder) else {
                return fail_bool(
                    error,
                    &StoreError::NoFolder(name_of(folder)),
                    StoreError::to_gerror,
                );
            };

            // A synthetic "Shared" root or owner heading names no mailbox a
            // server has ever heard of (ROADMAP item 179(b), finding F2). It
            // never has messages and never changes, so the right refresh is
            // to do nothing: asking the server would send it a mailbox id it
            // cannot resolve.
            if jmap_mail_sync::is_synthetic_folder_id(&mailbox) {
                return GTRUE;
            }

            let Some(store) = parent_store(folder) else {
                return fail_bool(error, &StoreError::Disconnected, StoreError::to_gerror);
            };

            crate::folder::follow_junk_setting(folder);

            // The stored state can be older than rows that a refresh added
            // while the load failed, so the folder lists in full.
            let loaded = load_missed_rows(summary);
            if !matches!(loaded, Loaded::Before) {
                forget_saved_state(summary);
            }
            if let Loaded::Now(rows) = &loaded
                && !rows.is_empty()
            {
                camel_folder_changed(folder, rows.as_ptr());
            }

            // With rows from another server gone, the summary has no state and
            // the folder lists in full.
            let origin = settle_origin(folder, summary);

            // Send the changes that wait on rows first, as IMAPX does. The
            // listing then already holds them.
            if !matches!(origin, Origin::Unsettled) {
                crate::deleted_folders::rescue_messages(folder, summary);
                crate::synchronize::push_queued_keywords(folder, summary);
                crate::expunge::send_requested_removals(folder, summary);
            }

            let _refreshing = Refreshing::start(summary);

            // The question this folder is in a position to ask. A summary that
            // remembers a state can ask what changed since it; one that does
            // not — a mailbox never refreshed, or one whose header was written
            // by a version of this provider that kept no state — has nothing
            // to ask from and lists, which is the same answer phrased as the
            // update the two paths share.
            //
            // The row count goes with the state because the two are one
            // question — what this folder holds, and when it was true — and
            // because the folder is the only side that has the count without
            // asking for it.
            //
            // A listing makes each row as its `Email/get` chunk arrives (see
            // `ListedRow`), and adds the rows under one lock at the end.
            let row_of = |message: MessageSummary| listed_row(summary, &message);
            let unlisted_before = unlisted(summary);
            let update = match summary_state(summary) {
                Some(since) => store.messages_since_into(
                    &mailbox,
                    owner.as_ref(),
                    &since,
                    summary_rows(summary),
                    mail_check(cancellable),
                    row_of,
                ),
                None => store
                    .messages_into(&mailbox, owner.as_ref(), row_of)
                    .map(|(state, messages)| MessageUpdate::Relisted { state, messages }),
            };
            let update = match update {
                Ok(update) => update,
                Err(failure) => return fail_bool(error, &failure, StoreError::to_gerror),
            };

            let rewrites_rows = !matches!(update, MessageUpdate::Unchanged(_));
            let (state, changes) = match update {
                // Nearly every poll, and the whole point of asking: the folder
                // is already right, one round trip said so, and the only thing
                // to record is that it is right as of a newer state.
                MessageUpdate::Unchanged(state) => (state, Changes::new()),
                // A delta says what this mailbox holds for the messages that
                // moved and what it no longer holds; every row neither list
                // names is left exactly where it is. Handing this to
                // `apply_listing` would empty the folder — see
                // [`crate::summary`].
                MessageUpdate::Changed {
                    state,
                    present,
                    absent,
                } => {
                    forget_saved_state(summary);
                    (state, apply_delta(summary, &present, &absent))
                }
                // And the whole mailbox: a first listing, or a server that
                // would not calculate a delta from the state of this folder.
                // Reconciled rather than applied: a listing is the mailbox, so
                // a row it does not name is a message that has left.
                MessageUpdate::Relisted { state, messages } => {
                    forget_saved_state(summary);
                    (state, apply_listed_rows(summary, messages))
                }
            };
            // Recorded after the rows and not before them, because what the
            // state says is what the rows are current as of: a summary that
            // claimed one it had not applied yet would, if the process died in
            // between, come back holding the older rows and asking for changes
            // since the newer state — and never hear about the ones in between.
            //
            // A row whose delete failed on disk is still in the folder. With no
            // state, the next refresh lists the mailbox in full and removes it.
            // The same is true for a row that is newer than the answer.
            // The same is true for rows that did not load.
            if matches!(loaded, Loaded::No) {
                tracing::warn!("the next refresh loads the rows again and lists the mailbox");
            } else if changes.kept().is_empty() {
                set_summary_state(summary, state);
            } else {
                tracing::warn!(
                    rows = changes.kept().len(),
                    "some rows are not settled, the next refresh lists the mailbox"
                );
            }
            store.forget_unlisted(&mailbox, |uid| {
                settled_row(summary, &c_string(uid.as_str()))
            });
            // The server had each of these messages before the request. With no row now,
            // the message left the folder again.
            let complete = !matches!(loaded, Loaded::No) && changes.kept().is_empty();
            let answered = unlisted(summary)
                .into_iter()
                .filter(|uid| {
                    let key = c_string(uid);
                    settled_row(summary, &key)
                        || (complete
                            && unlisted_before.contains(uid)
                            && camel_folder_summary_check_uid(summary, key.as_ptr()) == GFALSE)
                })
                .collect();
            forget_unlisted(summary, &answered);
            if rewrites_rows {
                // The disk has no state now. Without a save, a crash before
                // Camel saves makes the next start list the mailbox in full.
                let mut failure: *mut GError = ptr::null_mut();
                if camel_folder_summary_save(summary, &mut failure) == GFALSE {
                    tracing::warn!(
                        error = %crate::cache::describe(failure),
                        "could not save the summary after a refresh"
                    );
                }
                g_clear_error(&mut failure);
            }
            if !changes.is_empty() {
                camel_folder_changed(folder, changes.as_ptr());
            }
            // A changed `sessionState` can mean the folder list changed too
            // (ROADMAP item 214), and a `Send/Receive` run only refreshes
            // open folders, never the folder list on its own. Flag the
            // folder list here so a stale session surfaces through this path
            // as well as through a pushed `ShareNotification` or `Mailbox`.
            if store.session_is_stale() {
                camel_store_folder_info_stale(camel_folder_get_parent_store(folder));
            }
            GTRUE
        })
    }
}

/// The [`MailCheck`] of the operation that `cancellable` stands for.
///
/// Evolution refreshes all folders of one mail check with one cancellable, and
/// a click on Refresh has its own. The check lives on the cancellable, so it
/// goes away with the operation. NULL has no check: each folder asks.
///
/// # Safety
///
/// `cancellable` must be NULL or live for `'a`.
unsafe fn mail_check<'a>(cancellable: *mut GCancellable) -> Option<&'a MailCheck> {
    unsafe extern "C" fn free(check: gpointer) {
        // SAFETY: GObject gives back the box from below, one time.
        drop(unsafe { Box::from_raw(check.cast::<MailCheck>()) });
    }
    if cancellable.is_null() {
        return None;
    }
    let object = cancellable.cast();
    // SAFETY: a live object by the contract. Only this function uses the key.
    // It sets the data only where there is none, so a set box stays until the
    // object goes away.
    unsafe {
        if g_object_get_data(object, MAIL_CHECK.as_ptr()).is_null() {
            let check = Box::into_raw(Box::new(MailCheck::new())).cast();
            let none = ptr::null_mut();
            if g_object_replace_data(
                object,
                MAIL_CHECK.as_ptr(),
                none,
                check,
                Some(free),
                none.cast(),
            ) == GFALSE
            {
                free(check);
            }
        }
        g_object_get_data(object, MAIL_CHECK.as_ptr())
            .cast::<MailCheck>()
            .as_ref()
    }
}

/// Whether the rows of a folder belong to the connected account.
pub(crate) enum Origin {
    /// They did before the call, or the store has no connection.
    Same,
    /// They did not. The old rows are gone, and a uid from before the call
    /// names nothing.
    Changed,
    /// They do not, and some rows are still there, or the folder has no
    /// mailbox on this server.
    Unsettled,
}

/// Drops the rows and the cached bodies from a different server or account.
///
/// Their ids can name different messages on this server. So call this before
/// any request that takes an id from a row, not only before a listing.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `summary` at its summary.
pub(crate) unsafe fn settle_origin(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
) -> Origin {
    // SAFETY: the contract above. The folder keeps its store alive.
    unsafe {
        let Some(origin) = parent_store(folder).and_then(|store| store.origin()) else {
            return Origin::Same;
        };
        if let Err(failure) = settle_place(folder) {
            tracing::debug!(?failure, "the folder has no mailbox on this server yet");
            return Origin::Unsettled;
        }
        let jmap_folder = JmapFolder::borrow(folder);
        let Some(mailbox) = jmap_folder.and_then(JmapFolder::mailbox) else {
            return Origin::Unsettled;
        };
        let owner = jmap_folder.and_then(JmapFolder::owner);
        if let Some(cache) = JmapFolder::borrow(folder).and_then(JmapFolder::cache) {
            cache.adopt_origin(&origin);
        }
        let (dropped, settled) = match adopt_origin(summary, &origin, &mailbox, owner.as_ref()) {
            Adopted::Same => return Origin::Same,
            Adopted::Replaced(dropped) => (dropped, Origin::Changed),
            Adopted::Refused(dropped) => (dropped, Origin::Unsettled),
        };
        if !dropped.is_empty() {
            camel_folder_changed(folder, dropped.as_ptr());
        }
        settled
    }
}

/// Removes the state from the summary on disk before a refresh writes rows,
/// or before a transfer or an expunge removes a row that the server can still list.
///
/// Camel can save the summary while a refresh applies rows, and it writes the
/// rows before the state. A crash can thus leave new rows with an old state.
/// A delta from that old state does not name a message that arrived and left
/// after it (RFC 8620 §5.2), so its row stays for good. With no state on disk,
/// the next start lists the mailbox in full and removes such a row.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub(crate) unsafe fn forget_saved_state(summary: *mut CamelFolderSummary) {
    // SAFETY: the contract above. The save takes the summary lock itself.
    unsafe {
        if summary_state(summary).is_none() {
            return;
        }
        clear_summary_state(summary);
        let mut failure: *mut GError = ptr::null_mut();
        if camel_folder_summary_save(summary, &mut failure) == GFALSE {
            tracing::warn!(
                error = %crate::cache::describe(failure),
                "could not save the summary before a refresh"
            );
        }
        g_clear_error(&mut failure);
    }
}

/// The three things a refresh needs: the mailbox it lists, the account that
/// owns that mailbox, and the summary it lists into.
///
/// The mailbox and the summary come from [`crate::folder::new_folder`] and
/// neither can be absent on a folder it built, so `None` means a
/// `CamelJmapFolder` that something else constructed: a `g_object_new` on the
/// type, which is not how a folder is meant to arrive. Reported rather than
/// asserted, because a vfunc is not the place to take the process down.
///
/// The owner is `None` for an ordinary folder of the store's own account.
/// It comes from the folder and not from a lookup by mailbox id, because two
/// accounts can give the same id to different mailboxes
/// ([`crate::folder::JmapFolder::owner`]).
///
/// # Safety
///
/// `folder` must be NULL or point at a live `JmapFolder`.
unsafe fn target(folder: *mut CamelFolder) -> Option<(Id, Option<Id>, *mut CamelFolderSummary)> {
    // SAFETY: the contract above, and the summary accessor borrows what the
    // folder owns for as long as the folder lives.
    unsafe {
        let instance = JmapFolder::borrow(folder)?;
        let mailbox = instance.mailbox()?;
        let summary = camel_folder_get_folder_summary(folder);
        (!summary.is_null()).then_some((mailbox, instance.owner(), summary))
    }
}

/// The path Camel keys the folder by, for an error message about it.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn name_of(folder: *mut CamelFolder) -> String {
    // SAFETY: the accessor returns a string the folder owns and outlives the
    // call; `read_string` copies it.
    unsafe { read_string(camel_folder_get_full_name(folder)).unwrap_or_default() }
}
