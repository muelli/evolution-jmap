// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `synchronize_sync`: the vfunc that writes the keyword changes of the user
//! to the server.
//!
//! [`crate::refresh`] and [`crate::message`] read from the server. This module
//! writes which keywords a message has: read, important, junk and the labels of
//! the user. Other modules write other changes (for example [`crate::transfer`]
//! and [`crate::expunge`]).
//!
//! ## The work list is wider than the work
//!
//! There is no queue of pending writes. The work list is
//! `camel_folder_summary_get_changed`, which IMAPX also uses for its
//! synchronisation. The list holds the rows that Camel has not written to the
//! *summary database*. That is a superset of the rows that wait for the
//! *server*: a row that the folder only rebuilt is also on it.
//! `CAMEL_MESSAGE_FOLDER_FLAGGED` is the narrower mark: it shows that a change
//! of the user is outstanding.
//!
//! Thus the walk starts from the list but does not trust it. It diffs every row.
//! A row with no difference costs nothing, not even a connection, so closing a
//! folder is free. The walk clears the mark on every row that it settles. A
//! mark left set makes the row retry on every synchronisation while the folder
//! is open. A mark cleared without a write loses a change of the user silently.
//!
//! For the same reason, the two places that build rows from a listing
//! ([`crate::message_info::update_message_info`] and [`crate::summary`]) do not
//! set the mark. Camel's column setters and `camel_folder_summary_add` both mark
//! a row for the server. That is correct for a change of the user and wrong for
//! a description from the server.
//!
//! These two places also read and keep the mark, so a refresh cannot race this
//! walk. A listing that arrives between the click and this vfunc is applied
//! *around* the outstanding change, not over it. Thus the walk still finds the
//! difference that the user made. Without this, the listing would make the row
//! equal to the remembered server set: a row on the work list with nothing to
//! send.
//!
//! ## A difference, and the source of its two ends
//!
//! The request sends a `KeywordChange` of `jmap-mail-sync`: the difference
//! between the keywords of the last listing and the keywords the row has now. A
//! write of the full set would speak for every keyword, also the keywords that
//! no client here knows. The *before* set is a column of `CamelJmapMessageInfo`
//! that has only this purpose. The *after* set comes from Camel's flags word and
//! user flags, where the click of the user lands. A row with no real change thus
//! gives an empty change, and an empty change sends no request. This is
//! important: Camel marks rows dirty for reasons that are not keywords, and
//! Evolution synchronises each folder when it closes it.
//!
//! ## The effect of one row's failure on the other rows
//!
//! The walk tries every dirty row and, at the end, reports the first failure.
//! An alert gives the other reasons that undo a change (`crate::failures`).
//! A stop at the first failure is cheaper on a dead network but wrong on a live
//! one. A keyword that the server refuses for one message says nothing about the
//! next message. Also, every row after the refusal would wait for a write that
//! can never succeed. The cost: the walk finds a lost connection once for each
//! request.
//!
//! A message that another client destroyed is not a failure (see `settle`).
//!
//! ## A change that the server refuses for good
//!
//! No retry lands such a change ([`StoreError::refuses_retry`]). If it stays on
//! the row, each later walk fails, and the row shows a state that the server
//! does not have. Thus the walk undoes the change and reports the refusal. A
//! refresh reports no refusal, so it leaves the change to the next walk.
//!
//! ## Many rows in one request
//!
//! `push_rows` puts the changes of up to 100 rows into one `Email/set`. With one
//! request for each row, 500 messages marked as read take 500 round trips, one
//! after the other. The server answers for each message in the request, so one
//! refusal does not touch the other rows. If the server refuses the full request,
//! each change goes alone, because one bad object can cause that refusal.
//!
//! ## Deleted rows
//!
//! JMAP has no deleted keyword, so a deleted row gives no keyword change here.
//! [`crate::expunge`] does all of the removal, and this vfunc calls it after the
//! walk below. Without `expunge`, a deleted row outside the trash moves into the
//! trash, as IMAPX does with a real trash. With `expunge`, Camel also asks the
//! folder to remove the deleted rows.
//!
//! ## A filing still waiting for a connection
//!
//! [`crate::transfer`] writes *where* a message is filed, not a keyword. When
//! it cannot reach the server, it leaves the intended filing on the row
//! instead of failing, and marks the row the same way an unsaved flag change
//! is marked. This walk calls `crate::transfer::replay_filing` for each
//! queued row, beside the keyword diff above, so one reconnect flush settles
//! both kinds of unsent change on a row that has both.
//!
//! ## An append still waiting for a connection
//!
//! [`crate::append`] gives a message appended while offline a synthetic local
//! uid and a row of its own, instead of the row a listing would otherwise
//! build. That uid names nothing on the server, so the keyword-diff walk
//! above skips such a row outright rather than diff it as a keyword change.
//! This walk calls `crate::append::replay_append` for each queued row
//! instead, which uploads the message and replaces the row under the uid the
//! server gives back.
//!
//! ## Work Offline
//!
//! When the user takes the store offline, a keyword change has no connection.
//! The row keeps its mark and the walk does not fail: the reconnect flush
//! writes the change. An online store with no connection reports
//! `NOT_CONNECTED`, so that Camel connects again.
//!
//! The walk saves the summary when it had a changed row, also when all changes
//! reached the server. [`crate::expunge`] saves it after a failure and for a
//! removal. Camel's store-changes timer calls this vfunc, but no Camel code saves
//! the summary after it. Thus without this save, a crash loses an offline change,
//! or the record that the server has a change.
//!
//! ## Stopping a synchronisation
//!
//! The vfunc [`observe`]s the `cancellable` for the full call, so a stop occurs
//! between two writes, not inside one. Rows already written stay written and
//! lose their mark. This is the correct record: the server has those changes,
//! and the rows after the stop stay on the work list for the next
//! synchronisation.

use std::collections::HashSet;
use std::ffi::{CStr, CString};

use eds_sys::compat::{summary_dup_changed, summary_free_uids};
use eds_sys::{
    CamelFolder, CamelFolderClass, CamelFolderSummary, CamelMessageInfo, CamelOfflineStore,
    camel_folder_changed, camel_folder_get_folder_summary, camel_folder_get_full_name,
    camel_folder_get_parent_store, camel_folder_summary_get, camel_folder_summary_lock,
    camel_folder_summary_save, camel_folder_summary_unlock,
    camel_message_info_freeze_notifications, camel_message_info_get_folder_flagged_stamp,
    camel_message_info_property_lock, camel_message_info_property_unlock,
    camel_message_info_set_dirty, camel_message_info_set_folder_flagged,
    camel_message_info_thaw_notifications, camel_offline_store_get_online,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error, gboolean, gchar};
use jmap_backend_core::cancel::observe;
use jmap_backend_core::error::fail_bool;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard_bool;
use jmap_mail_sync::{KeywordChange, Keywords};
use jmap_proto::Id;

use crate::append::{Replayed, announce_too_large, replay_append};
use crate::changes::Changes;
use crate::clicks::{share_clicks, tell_sent};
use crate::connect::StoreError;
use crate::expunge::Walk;
use crate::failures::Failures;
use crate::folder::{JmapFolder, parent_store};
use crate::junk::{JunkWalk, Marked, file_marked_row, has_junk_mark};
use crate::message_info::{
    compared_keywords, junk_click, note_unsure_keywords, pending_append, pending_filing,
    removal_requested, server_keywords, set_junk_click, set_server_keywords, undo_refused_change,
    unsure_keywords,
};
use crate::refresh::{Origin, settle_origin};
use crate::store::JmapStore;
use crate::summary::{remove_settled_row, summary_state};
use crate::transfer::{Mark, Replay, queue_undeleted, replay_filing, settle_other_rows};

/// Installs the write vfunc of the folder on a class whose first member is a
/// `CamelFolderClass`.
///
/// # Safety
///
/// `class` must point at an initialised class struct that starts with a
/// `CamelFolderClass` (every descendant of `CamelFolder` does).
pub unsafe fn install_vfuncs(class: *mut CamelFolderClass) {
    // SAFETY: the contract above.
    let vfuncs = unsafe { &mut *class };
    vfuncs.synchronize_sync = Some(synchronize_sync);
}

/// Writes every queued change of this folder and removes the written changes
/// from the work list.
///
/// Returns `TRUE` if nothing failed, otherwise `FALSE` with the error set. This
/// is Camel's convention: callers of `camel_folder_synchronize_sync` test it to
/// know that the folder is saved.
unsafe extern "C" fn synchronize_sync(
    folder: *mut CamelFolder,
    expunge: gboolean,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Camel's contract for the vfunc: a valid instance of ours, and an
    // out-parameter that is NULL or writable and currently NULL.
    unsafe {
        guard_bool("synchronize_sync", error, || {
            // SAFETY: Camel keeps its cancellable alive for the full call, so
            // it outlives this observation. Thus every request below stops when
            // the user presses Stop.
            let _cancel = observe(cancellable);

            let summary = camel_folder_get_folder_summary(folder);
            if summary.is_null() {
                return fail_bool(
                    error,
                    &StoreError::NoFolder(name_of(folder)),
                    StoreError::to_gerror,
                );
            }

            if matches!(settle_origin(folder, summary), Origin::Unsettled) {
                return GTRUE;
            }

            let mut failures = Failures::default();
            let mut changes = Changes::new();
            let offline = taken_offline(folder);
            let mut unsent_keywords = false;
            let mut refused = HashSet::new();
            let queued = queued_rows(summary);
            queue_undeleted(folder, summary, &queued);
            let mut walk = JunkWalk::default();
            // Without a connection, nothing goes out. The mode of the store does
            // not tell this: it can still be offline just after a connect.
            let mut shared = Vec::new();
            if parent_store(folder).is_some_and(JmapStore::is_connected) {
                let uids = queued.iter().map(CString::as_c_str);
                shared = share_clicks(&mut walk, folder, summary, uids);
            }
            for unwritten in push_rows(folder, summary, &not_removed(summary, &queued)) {
                unsent_keywords |= !unwritten.problem.refuses_retry();
                unwritten.undo_if_final(summary);
                match unwritten.problem {
                    // The row keeps its mark for the reconnect flush.
                    StoreError::Disconnected if offline => {}
                    problem => failures.add(problem),
                }
            }
            tell_sent(&walk, summary, shared);
            for uid in &queued {
                // The upload goes first: until it lands, the uid of the row names
                // no message, so nothing can file or mark it. The new row takes
                // the pending filing over.
                let mut landed = None;
                match replay_append(folder, summary, uid) {
                    Ok(Replayed::Landed(new_uid)) => {
                        // SAFETY: a live summary and a NUL-terminated uid.
                        if remove_settled_row(summary, uid)
                            && let Ok(old_text) = uid.to_str()
                        {
                            changes.remove(old_text);
                        }
                        if let Ok(new_text) = new_uid.to_str() {
                            changes.add(new_text);
                        }
                        landed = Some(new_uid);
                    }
                    // The message stays, and the rest of the walk goes on.
                    Ok(Replayed::TooLarge { refusal, news }) => {
                        if news {
                            announce_too_large(folder, summary, uid, &refusal);
                            changes.change(&uid.to_string_lossy());
                        }
                    }
                    Ok(Replayed::Nothing) => {}
                    Err(problem) => {
                        if problem.refuses_retry() {
                            refused.insert(uid.clone());
                        }
                        failures.add(problem);
                    }
                }
                let landed_here = landed.is_some();
                let uid = landed.as_deref().unwrap_or(uid);
                // `push_rows` had the rows with no junk mark, but not a new row.
                let failure = if landed_here || waits_for_a_move(summary, uid) {
                    send_row(&mut walk, folder, summary, uid, &mut changes, true)
                } else if unsent_keywords && filing_drops_keywords(summary, uid) {
                    // The next walk sends the keywords, then the filing.
                    continue;
                } else {
                    send_filing(&mut walk, folder, summary, uid, &mut changes).failure
                };
                match failure {
                    // The row keeps its mark for the reconnect flush.
                    Some(StoreError::Disconnected) if offline => {}
                    Some(problem) => failures.add(problem),
                    None => {}
                }
            }
            let landed = std::mem::take(&mut walk.landed);
            // This saves and announces the other folders that got a row.
            drop(walk);
            settle_other_rows(folder, landed);

            // Write to disk now what waits and what the server has. After a crash, an
            // old row loses a change that the user sees, or undoes a later one.
            if !queued.is_empty() {
                save_rows(summary);
            }

            // This updates an open message list with a filing that just
            // landed. The summary rows only supply the next list that is drawn.
            if !changes.is_empty() {
                // SAFETY: a live folder, and a change info this owns for the call.
                camel_folder_changed(folder, changes.as_ptr());
            }

            // Remove after the keyword walk, for two reasons. A row to be
            // removed can have an unsaved change (read, then deleted, is
            // usual). Also, the walk clears the marks that would retry.
            let walk = if expunge != GFALSE {
                Walk::Synchronize
            } else {
                Walk::FileInTrash
            };
            crate::expunge::expunge_folder(folder, walk, &refused, &mut failures);

            match failures.report(folder) {
                Some(problem) => fail_bool(error, &problem, StoreError::to_gerror),
                None => GTRUE,
            }
        })
    }
}

/// Writes the changed rows to disk. A failure is not reported: a later save tries again.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub(crate) unsafe fn save_rows(summary: *mut CamelFolderSummary) {
    let mut error: *mut GError = std::ptr::null_mut();
    // SAFETY: the contract above, and an out-parameter that is writable and NULL.
    unsafe {
        camel_folder_summary_save(summary, &mut error);
        g_clear_error(&mut error);
    }
}

/// The uids of the rows that Camel has not written back (the work list).
///
/// The list holds every row that waits for the server, and also rows that wait
/// only for the summary database (see the module header). The diff separates them.
///
/// This copies the uids and frees Camel's array before it sends a request. The
/// folder can add rows during the requests of the walk.
/// A row that arrives during the walk cannot be an unsent change of the user, so
/// the walk ignores it. `unsent` handles a row that disappears during the walk.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn queued_rows(summary: *mut CamelFolderSummary) -> Vec<CString> {
    // SAFETY: the contract above. `summary_dup_changed` returns an array that the
    // caller owns and frees with `summary_free_uids`. The array holds its own
    // reference to each uid in it.
    unsafe {
        let queued = summary_dup_changed(summary);
        if queued.is_null() {
            return Vec::new();
        }
        let uids = (0..(*queued).len)
            .filter_map(|index| {
                let uid: *const gchar = (*queued).pdata.add(index as usize).read().cast();
                (!uid.is_null()).then(|| CStr::from_ptr(uid).to_owned())
            })
            .collect();
        summary_free_uids(queued);
        uids
    }
}

/// The rows of `uids` that do not wait for their removal.
///
/// The removal goes out instead of the keywords. A keyword write would also
/// make the message look changed by another client (`crate::expunge`). A move
/// takes the removal back, so [`crate::transfer`] still sends the keywords.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn not_removed(summary: *mut CamelFolderSummary, uids: &[CString]) -> Vec<CString> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    let removed = |uid: &CStr| unsafe {
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())).is_some_and(|info| {
            removal_requested(info.as_ptr()) && pending_filing(info.as_ptr()).is_none()
        })
    };
    uids.iter().filter(|uid| !removed(uid)).cloned().collect()
}

/// Sends the keyword change of each queued row, before a refresh lists the
/// folder.
///
/// IMAPX also writes its changes before each refresh. Work Online skips its
/// flush when the store is already connecting, so a refresh can be the first
/// call with a connection. A row that fails keeps its mark for the next
/// synchronisation, and the refresh continues.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `summary` at its summary.
pub(crate) unsafe fn push_queued_keywords(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
) {
    let mut walk = JunkWalk::of_refresh();
    let mut changes = Changes::new();
    // SAFETY: the contract above. `Changes` owns what `camel_folder_changed`
    // reads, and the error out-parameter is writable and NULL.
    unsafe {
        let queued = queued_rows(summary);
        // The listing would remove these rows.
        queue_undeleted(folder, summary, &queued);
        // Camel holds the name of a folder that opens for the first time, so this
        // walk must open no other folder then.
        let mut shared = Vec::new();
        if summary_state(summary).is_some() {
            let uids = queued.iter().map(CString::as_c_str);
            shared = share_clicks(&mut walk, folder, summary, uids);
        }
        let rows = not_removed(summary, &queued);
        for Unwritten { problem, .. } in push_rows(folder, summary, &rows) {
            tracing::debug!(%problem, "a queued keyword change waits");
        }
        tell_sent(&walk, summary, shared);
        for uid in &queued {
            if !waits_for_a_move(summary, uid) {
                continue;
            }
            let failure = send_row(&mut walk, folder, summary, uid, &mut changes, false);
            if let Some(problem) = failure {
                tracing::debug!(uid = ?uid, %problem, "a queued keyword change waits");
            }
        }
        let landed = std::mem::take(&mut walk.landed);
        drop(walk);
        settle_other_rows(folder, landed);
        // The refresh can fail before its own save.
        if !queued.is_empty() {
            save_rows(summary);
        }
        if !changes.is_empty() {
            camel_folder_changed(folder, changes.as_ptr());
        }
    }
}

/// Sends the keyword change of one row, and with `filings` also a filing that
/// waits (the offline queue of [`crate::transfer`]).
///
/// Camel marks a row `CAMEL_MESSAGE_FOLDER_FLAGGED` for either reason, and a
/// row can carry both at once. A junk mark is the exception: it goes together
/// with its filing, in both cases of `filings`.
///
/// A removal and a failure can both occur: a filing the server refuses for
/// good takes its own destination row away and still reports the reason.
///
/// With `filings`, a change that the server refuses for good is undone, so the
/// caller must report the failure.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn send_row(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    changes: &mut Changes,
    filings: bool,
) -> Option<StoreError> {
    // SAFETY: the contract above.
    let marked = unsafe { waits_for_a_move(summary, uid) };
    // Camel holds the name of a folder that opens for the first time. A move
    // opens the other folder, whose walk can wait for that name for ever.
    // SAFETY: the contract above.
    if marked && !filings && unsafe { summary_state(summary) }.is_none() {
        return None;
    }
    // The code below reads the row again, after the turn of the other folder.
    // SAFETY: the contract above.
    let store = unsafe { parent_store(folder) }.filter(|_| marked);
    let _turn = store.and_then(JmapStore::junk_turn);
    // Get the row out of the way of the mark that moves it, twice at most:
    // after a refused filing, the mark looks for a new destination.
    let mut refused = None;
    loop {
        // SAFETY: the contract above.
        match unsafe { file_marked_row(walk, folder, summary, uid) } {
            Ok(Marked::Filed { remove, failure }) => {
                if remove {
                    // SAFETY: the contract above.
                    unsafe { remove_row(summary, uid, changes) };
                }
                return failure;
            }
            Err(problem) => return Some(problem),
            Ok(Marked::Plain) => {}
        }
        if refused.is_some() {
            return refused;
        }

        // SAFETY: the contract above.
        let pushed = unsafe { push_one(folder, summary, uid, filings) };
        let with_filing = matches!(pushed, Ok(Pushed::WithFiling));
        let mut failure = pushed.err();
        // The next walk sends the keywords, then the filing.
        // SAFETY: the contract above.
        let held = failure
            .as_ref()
            .is_some_and(|problem| !problem.refuses_retry())
            && unsafe { filing_drops_keywords(summary, uid) };
        if (filings && !held) || with_filing {
            // SAFETY: the contract above.
            let replay = unsafe { send_filing(walk, folder, summary, uid, changes) };
            if let Some(problem) = replay.failure {
                if with_filing && !replay.remove && problem.refuses_retry() {
                    refused = Some(problem);
                    continue;
                }
                failure.get_or_insert(problem);
            }
        }
        return failure;
    }
}

/// Sends the filing that waits on the row, and removes the row if the message
/// left the folder.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn send_filing(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    changes: &mut Changes,
) -> Replay {
    // SAFETY: the contract above.
    unsafe {
        let mut replay = replay_filing(walk, folder, summary, uid, Mark::Send);
        if let Some(sent) = replay.landed.take() {
            walk.landed.push((uid.to_owned(), sent));
        }
        if replay.remove {
            remove_row(summary, uid, changes);
        }
        replay
    }
}

/// Removes the row and records it in `changes`.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn remove_row(summary: *mut CamelFolderSummary, uid: &CStr, changes: &mut Changes) {
    // SAFETY: the contract above.
    if unsafe { remove_settled_row(summary, uid) }
        && let Ok(text) = uid.to_str()
    {
        changes.remove(text);
    }
}

/// Whether the row has a junk mark, which can move it. A row that waits for its
/// removal does not move ([`not_removed`]).
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn waits_for_a_move(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())).is_some_and(|row| {
            has_junk_mark(row.as_ptr())
                && (!removal_requested(row.as_ptr()) || pending_filing(row.as_ptr()).is_some())
        })
    }
}

/// A row with a keyword change for the server, as it was before the request.
pub(crate) struct Unsent {
    info: Owned<CamelMessageInfo>,
    stamp: u32,
    after: Keywords,
    change: (Id, KeywordChange),
}

/// A failure of [`push_rows`], with its row if the server answered for one row.
pub(crate) struct Unwritten {
    pub(crate) problem: StoreError,
    row: Option<Unsent>,
}

impl Unwritten {
    /// Undoes the change if no retry can land it. The caller must report
    /// `problem` to the user.
    ///
    /// # Safety
    ///
    /// The row must be a row of the live `summary`.
    unsafe fn undo_if_final(&self, summary: *mut CamelFolderSummary) {
        let Some(row) = &self.row else { return };
        if !self.problem.refuses_retry() {
            return;
        }
        let info = row.info.as_ptr();
        // SAFETY: the contract above. The two locks are recursive, and
        // `settle_written` takes them in the same order. The thaw comes after
        // the unlock, because it notifies the folder.
        unsafe {
            camel_message_info_freeze_notifications(info);
            camel_folder_summary_lock(summary);
            camel_message_info_property_lock(info);
            let newer = undo_refused_change(info, &row.change.1);
            // A newer click and a queued filing still wait for the server.
            if !newer && pending_filing(info).is_none() {
                set_junk_click(info, None);
                camel_message_info_set_folder_flagged(info, GFALSE);
            }
            camel_message_info_property_unlock(info);
            camel_folder_summary_unlock(summary);
            camel_message_info_thaw_notifications(info);
        }
    }
}

/// Sends the keyword changes of the rows `uids`, many in one request, and
/// removes each settled row from the work list (see [`push_row`]).
///
/// Returns the failures: one for each refused row, or one for a request that
/// failed as a whole. The rows of such a request keep their marks.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `summary` at its summary.
pub(crate) unsafe fn push_rows(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uids: &[CString],
) -> Vec<Unwritten> {
    // SAFETY: the contract above.
    let store = unsafe { parent_store(folder) };
    let limit = store.map_or(1, |store| store.changes_per_request());
    let mut failures = Vec::new();
    let mut uids = uids.iter();
    loop {
        // Read the rows immediately before their request, not all at the
        // start: a click during an earlier request then goes with this one.
        // SAFETY: the contract above.
        let batch: Vec<Unsent> = uids
            .by_ref()
            .filter_map(|uid| unsafe { unsent(folder, summary, uid, Marks::Keep) })
            .take(limit)
            .collect();
        if batch.is_empty() {
            return failures;
        }
        // SAFETY: the contract above.
        failures.extend(unsafe { push_batch(folder, summary, batch) });
    }
}

/// Sends the keyword changes of the rows `uids`, before their messages move into the trash
/// and the rows go. Returns the rows that still have a change to send.
///
/// A change that the server refuses for good is undone, and `failures` gets each failure.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `summary` at its summary.
pub(crate) unsafe fn push_before_removal(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uids: &[CString],
    failures: &mut Failures,
) -> HashSet<CString> {
    let mut add = |problem: StoreError| {
        let waits = !problem.refuses_retry();
        if !matches!(problem, StoreError::Disconnected) {
            failures.add(problem);
        }
        waits
    };
    let mut fails = false;
    let mut waiting = HashSet::new();
    // SAFETY: the contract above.
    unsafe {
        for unwritten in push_rows(folder, summary, uids) {
            unwritten.undo_if_final(summary);
            fails |= add(unwritten.problem);
        }
        for uid in uids {
            // A junk mark is not in the requests above.
            if unsent(folder, summary, uid, Marks::Send).is_none() {
                continue;
            }
            // Without the server, one try is enough for all rows.
            fails = fails || push_one(folder, summary, uid, true).is_err_and(&mut add);
            if fails {
                waiting.insert(uid.clone());
            }
        }
    }
    waiting
}

/// Sends the changes of `batch` with one request and settles the rows.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `summary` at its summary.
/// Each row of `batch` must be a row of `summary`.
unsafe fn push_batch(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    mut batch: Vec<Unsent>,
) -> Vec<Unwritten> {
    let unwritten = |row: Unsent, outcome| {
        // SAFETY: the contract above.
        let problem = unsafe { settle(summary, &row, outcome) }.err()?;
        let row = Some(row);
        Some(Unwritten { problem, row })
    };
    let send_alone = |row: Unsent| {
        // SAFETY: the contract above.
        let outcome = unsafe { send(folder, &row) };
        unwritten(row, outcome)
    };
    if batch.len() == 1 {
        return batch.pop().and_then(send_alone).into_iter().collect();
    }
    // SAFETY: the contract above.
    let (store, owner) = unsafe { (parent_store(folder), owner_of(folder)) };
    let changes: Vec<_> = batch.iter().map(|row| row.change.clone()).collect();
    let sent = match store {
        Some(store) => store.set_many_keywords(&changes, owner.as_ref()),
        None => Err(StoreError::Disconnected),
    };
    match sent {
        Ok(outcomes) => std::iter::zip(batch, outcomes)
            .filter_map(|(row, outcome)| unwritten(row, outcome))
            .collect(),
        Err(problem) if one_change_can_cause(&problem) => {
            tracing::debug!(%problem, "the server refused the request, sending each change alone");
            batch.into_iter().filter_map(send_alone).collect()
        }
        Err(problem) => {
            for row in &batch {
                // SAFETY: the contract above.
                unsafe { note_no_answer(row, &problem) };
            }
            vec![Unwritten { problem, row: None }]
        }
    }
}

/// Whether one bad change, or the size of the request, can be the reason that
/// the server refused the full request.
pub(crate) fn one_change_can_cause(problem: &StoreError) -> bool {
    use jmap_client::Error;
    matches!(
        problem,
        StoreError::Client(
            Error::Method(_)
                | Error::RequestTooLarge { .. }
                | Error::Http {
                    status: 400 | 413 | 500,
                    ..
                }
        )
    )
}

/// Sends the change of one row, and removes the row from the work list if the
/// row is settled.
///
/// A row is settled in three cases. The third case is the important one:
///
/// - The write succeeded. The remembered set of the row becomes the set just
///   written. If not, the *next* change would diff against an old server set.
/// - There was nothing to write. Most rows on the work list are this case: rows
///   that Camel has not saved to its database, or rows dirty for a change that is
///   not a keyword (JMAP has no keyword for the local mark `CAMEL_MESSAGE_DELETED`).
///   Such a row sends no request and opens no connection. Thus closing a folder
///   of unchanged mail is free.
/// - The message is gone. Another client that destroys a message is usual, not a
///   fault. A uid in a summary is a claim about the last listing, so the flag
///   change is moot, not failed. As a failure, it would show the user an alert
///   about a message that does not exist. Left on the work list, it would retry a
///   write that can never succeed. The next refresh removes the row, because a
///   refresh finds messages that left the mailbox.
///
/// A row with a queued filing is not settled by a write or by no write: it
/// keeps its mark until [`replay_filing`] sends the filing.
///
/// A junk mark on a row with a queued filing is not sent here: see [`Pushed`].
///
/// [`crate::transfer`] also calls this function before it removes a row. A move
/// removes the row, and the row is the only record of a change the user has not saved.
///
/// A row with no remembered set (loaded from a summary older than that column)
/// diffs against the empty set. `CamelJmapMessageInfo` documents this safe
/// degradation: a diff from the empty set adds keywords and removes none.
///
/// No lock of the summary is held during the request. A lock for that time
/// prevents the message list from drawing while the last click saves.
/// `camel_folder_summary_get` takes the lock itself, only for as long as it needs
/// it. A parallel refresh can renew the remembered set of the row from a new
/// listing. [`settle`] then overwrites it with the result of the write, the
/// more recent of the two answers. The user can also change the row during the
/// request. Camel then increments `folder_flagged_stamp`, and the row keeps its
/// mark for the next synchronisation.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `summary` at its summary.
pub(crate) unsafe fn push_row(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> Result<Pushed, StoreError> {
    // SAFETY: the contract above.
    unsafe { push_one(folder, summary, uid, false) }
}

/// [`push_row`]. With `undo`, a change that the server refuses for good is
/// undone, and the caller must report the failure to the user.
///
/// # Safety
///
/// As [`push_row`].
unsafe fn push_one(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    undo: bool,
) -> Result<Pushed, StoreError> {
    // SAFETY: the contract above. `row` holds a reference to its live row.
    unsafe {
        let Some(row) = unsent(folder, summary, uid, Marks::Send) else {
            return Ok(Pushed::Settled);
        };
        let change = &row.change.1;
        if (change.marks_junk() || change.marks_not_junk())
            && pending_filing(row.info.as_ptr())
                .is_some_and(|filing| filing.other_account().is_none())
        {
            return Ok(Pushed::WithFiling);
        }
        let Err(problem) = settle(summary, &row, send(folder, &row)) else {
            return Ok(Pushed::Settled);
        };
        let row = Some(row);
        let unwritten = Unwritten { problem, row };
        if undo {
            unwritten.undo_if_final(summary);
        }
        Err(unwritten.problem)
    }
}

/// Whether the queued filing of the row `uid` would lose a keyword change.
///
/// A copy in a different account gets the keywords that the server has, and no
/// row there carries the change of the user.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn filing_drops_keywords(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. `info` owns the reference to the row.
    unsafe {
        let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) else {
            return false;
        };
        let (before, after) = compared_keywords(info.as_ptr());
        pending_filing(info.as_ptr()).is_some_and(|filing| filing.other_account().is_some())
            && !KeywordChange::between(&before, &after).is_empty()
    }
}

/// What [`unsent`] does with a row that has a junk mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Marks {
    /// Leave the row as it is, for [`send_row`]: the mark can move the message.
    Keep,
    Send,
}

/// The change of the row `uid` for the server, or `None` if it has none. A row
/// with no change to send is settled here.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `summary` at its summary.
pub(crate) unsafe fn unsent(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    marks: Marks,
) -> Option<Unsent> {
    // SAFETY: the contract above. `summary_get` returns a reference that `info`
    // owns. `None` means that a parallel refresh removed the row after the work
    // list named it: there is nothing to send and nothing to clear.
    unsafe {
        let info = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))?;
        if pending_append(info.as_ptr()).is_some() {
            // This uid is `crate::append`'s own synthetic one: it names nothing
            // on the server, so there is no keyword state to diff it against.
            // `crate::append::replay_append`, called later in the same walk, is
            // the only thing allowed to touch this row until the append lands.
            return None;
        }

        // The stamp and the keywords are read together. A change of the user
        // after this point increments the stamp.
        camel_message_info_property_lock(info.as_ptr());
        let stamp = camel_message_info_get_folder_flagged_stamp(info.as_ptr());
        let (before, after) = compared_keywords(info.as_ptr());
        let click = junk_click(info.as_ptr());
        camel_message_info_property_unlock(info.as_ptr());
        let change = KeywordChange::between(&before, &after);

        let marked = click.is_some() || change.marks_junk() || change.marks_not_junk();
        if marked && marks == Marks::Keep {
            return None;
        }
        if change.is_empty() {
            settle_written(summary, info.as_ptr(), stamp, after);
            return None;
        }
        // A uid that is not valid text cannot go to the server. Keep the row on
        // the work list: do not settle a row with no write.
        let text = uid.to_str().ok()?;
        let change = permitted_by_rights(folder, change);
        if change.is_empty() {
            // `Mailbox.myRights` (RFC 8621 §2) refuses this change, the way a
            // read-only IMAP mailbox keeps a local mark unmailed. Settle the
            // row with no request and no error.
            tracing::debug!(uid = text, "myRights refuses this keyword change");
            settle_written(summary, info.as_ptr(), stamp, after);
            return None;
        }
        Some(Unsent {
            info,
            stamp,
            after,
            change: (Id::new(text), change),
        })
    }
}

/// What [`push_row`] did with the keyword change of a row.
pub(crate) enum Pushed {
    /// The row has no keyword change to send any more.
    Settled,
    /// The change is a junk mark, and the row has a filing that waits.
    /// [`replay_filing`] sends both in one request, so that the server learns
    /// once.
    WithFiling,
}

/// The part of `change` that the user may write in the mailbox of `folder`.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
pub(crate) unsafe fn permitted_by_rights(
    folder: *mut CamelFolder,
    change: KeywordChange,
) -> KeywordChange {
    // SAFETY: the contract above.
    let (store, mailbox, owner) = unsafe {
        let mailbox = JmapFolder::borrow(folder).and_then(JmapFolder::mailbox);
        (parent_store(folder), mailbox, owner_of(folder))
    };
    match (store, mailbox) {
        (Some(store), Some(mailbox)) => change.permitted(
            store.may_set_seen(&mailbox, owner.as_ref()),
            store.may_set_keywords(&mailbox, owner.as_ref()),
        ),
        _ => change,
    }
}

/// The account that owns the mailbox of `folder`, if it is a shared one.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn owner_of(folder: *mut CamelFolder) -> Option<Id> {
    // SAFETY: the contract above.
    unsafe { JmapFolder::borrow(folder) }.and_then(JmapFolder::owner)
}

/// Sends the change of `row` with its own request.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn send(folder: *mut CamelFolder, row: &Unsent) -> Result<(), StoreError> {
    // SAFETY: the contract above.
    let (store, owner) = unsafe { (parent_store(folder), owner_of(folder)) };
    let (uid, change) = &row.change;
    store
        .ok_or(StoreError::Disconnected)?
        .set_keywords(uid, change, owner.as_ref())
}

/// Records the answer of the server for `row`. A message that is gone settles
/// the row and is no failure (see [`push_row`]).
///
/// # Safety
///
/// `row` must be a row of the live `summary`.
unsafe fn settle(
    summary: *mut CamelFolderSummary,
    row: &Unsent,
    outcome: Result<(), StoreError>,
) -> Result<(), StoreError> {
    match outcome {
        Ok(()) => {
            // SAFETY: the contract above.
            unsafe { settle_written(summary, row.info.as_ptr(), row.stamp, row.after.clone()) };
            Ok(())
        }
        Err(StoreError::NoMessage(_)) => {
            // SAFETY: the contract above.
            unsafe { camel_message_info_set_folder_flagged(row.info.as_ptr(), GFALSE) };
            Ok(())
        }
        Err(problem) => {
            // SAFETY: the contract above.
            unsafe { note_no_answer(row, &problem) };
            Err(problem)
        }
    }
}

/// Remembers the keywords of `row` that the server can have in spite of `problem`.
///
/// # Safety
///
/// `row` must be a live row.
unsafe fn note_no_answer(row: &Unsent, problem: &StoreError) {
    if problem.can_have_landed() {
        // SAFETY: the contract above.
        unsafe { note_unsure_keywords(row.info.as_ptr(), &row.change.1) };
    }
}

/// Records that the server holds the keywords `after`, and clears the mark of
/// the row if nothing else waits.
///
/// # Safety
///
/// `info` must point at a live row of the live `summary`.
unsafe fn settle_written(
    summary: *mut CamelFolderSummary,
    info: *mut CamelMessageInfo,
    stamp: u32,
    after: Keywords,
) {
    // SAFETY: the contract above. IMAPX takes the same two locks in the same
    // order.
    unsafe {
        camel_folder_summary_lock(summary);
        camel_message_info_property_lock(info);
        if server_keywords(info).as_ref() != Some(&after) || unsure_keywords(info).is_some() {
            // Camel does not know this column, so nothing else marks the row for a save.
            set_server_keywords(info, after);
            camel_message_info_set_dirty(info, GTRUE);
        }
        // A click during the request incremented the stamp: keep its mark.
        // A queued filing keeps the mark too: `replay_filing` clears it when
        // the filing lands. A refresh sends keywords and never replays a filing.
        if camel_message_info_get_folder_flagged_stamp(info) == stamp
            && pending_filing(info).is_none()
        {
            // The click is done: the settings or the rights keep the message here.
            set_junk_click(info, None);
            camel_message_info_set_folder_flagged(info, GFALSE);
        }
        camel_message_info_property_unlock(info);
        camel_folder_summary_unlock(summary);
    }
}

/// Whether the store of `folder` is in Work Offline mode.
///
/// Offline, a keyword change waits for the reconnect flush, as IMAPX does.
/// An online store with no connection still reports `NOT_CONNECTED`.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn taken_offline(folder: *mut CamelFolder) -> bool {
    // SAFETY: the contract above. The parent store of a folder of this
    // provider is a `CamelJmapStore`, which is a `CamelOfflineStore`.
    unsafe {
        let store = camel_folder_get_parent_store(folder);
        !store.is_null()
            && camel_offline_store_get_online(store.cast::<CamelOfflineStore>()) == GFALSE
    }
}

/// The path that Camel uses as the key of the folder, for an error message.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn name_of(folder: *mut CamelFolder) -> String {
    // SAFETY: the accessor returns a string that the folder owns and that
    // outlives the call. `read_string` copies it.
    unsafe { read_string(camel_folder_get_full_name(folder)).unwrap_or_default() }
}
