// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `expunge_sync`: the vfunc that removes the messages that the user deleted.
//!
//! ## Why the deleted mark goes to this vfunc
//!
//! `CAMEL_MESSAGE_DELETED` is a Camel flag. JMAP has no deleted keyword (refer
//! to `FLAGS_FROM_JMAP` in [`crate::message_info`]). Thus [`crate::synchronize`]
//! does not write the mark. The mark is a request to remove the message, and
//! Camel sends that request through this vfunc.
//!
//! ## The write for each message
//!
//! If the account has a mailbox with the `trash` role, the model is IMAPX with
//! a real trash. A deleted message outside the trash moves into the trash
//! (`trash_message` in `jmap-mail-sync`). In the trash, a message is destroyed,
//! and "Empty Trash" removes every message there, marked or not. Nothing marks
//! a message that a move put in the trash. Without a trash, a deleted message
//! is destroyed.
//!
//! `expunge_message` in `jmap-mail-sync` decides the destroy for each message.
//! RFC 8621 §4.6 makes `mailboxIds` a set, so a message can also be in a
//! different mailbox. In that case, a destroy would also remove that copy.
//!
//! ## The work list
//!
//! This module walks the full summary and tests the flag, as the Camel providers
//! do. It does not use `camel_folder_summary_get_changed`: that list holds only
//! rows not yet written to the Camel database. A row marked before the last
//! synchronization is not on it.
//!
//! ## Many messages in one request
//!
//! `remove_messages` in `jmap-mail-sync` reads the mailboxes of up to 100
//! messages with one request, and writes the removals with a second one. The
//! server answers for each message. If the server refuses the full request,
//! each message goes alone, because one bad object can cause that refusal.
//!
//! The user can undelete a row while the walk runs. The walk reads the mark
//! again before each read and before each write.
//!
//! ## A queued copy in a different folder
//!
//! Offline, the user can move a message into the trash and copy it out again.
//! Only the row in the other folder knows of that copy. So the walk sends such
//! copies before it destroys a message, and a copy that does not land keeps it.
//!
//! ## A message that waits for its upload
//!
//! Outside the trash, such a message stays until its upload lands. It leaves at
//! once if no upload can land, because that is the way out for the user.
//!
//! ## Failures
//!
//! The walk tries every marked row and reports the first failure at the end. A
//! failure for one message tells nothing about the next message.
//!
//! No retry lands a removal that the server refuses for good
//! ([`StoreError::refuses_retry`]). The walk takes the mark off such a row, so
//! the message shows again, and reports the refusal. A refresh reports nothing,
//! so it leaves the row to the next walk.
//!
//! A message that another client destroyed is not a failure. Its row is removed.
//! A server can also answer `notFound` for a message that it still lists. Thus
//! the walk first forgets the state of the folder (`forget_saved_state`). The
//! next refresh lists the mailbox in full and brings such a row back.
//!
//! ## Row removal
//!
//! The rows are removed immediately, not at the next refresh. Until a refresh,
//! the message list would show messages that are not on the server.
//! `camel_folder_changed` updates an open message list.
//!
//! ## A removal that got no answer
//!
//! The row stays, and the user can undelete it, but the server can have removed the message.
//! So the row remembers that the server can miss it here (`note_no_answer_for`). A walk of
//! another folder then files it here again before it destroys the message there.
//!
//! ## Cancellation
//!
//! The call [`observe`]s the `cancellable`. A stop is a failure of the walk. The
//! rows before the stop are removed, and the rows after it stay marked.
//!
//! ## Offline
//!
//! The removals of `JmapStore` fail with `StoreError::Disconnected` with no
//! connection. This walk treats that failure as "write it later", not as a
//! failure of the walk: it leaves the row marked and moves to the next one. A
//! later walk, whether the user's own or the generic reconnect flush
//! `CamelOfflineStore` runs, finds the row again and writes the removal then.
//!
//! The mark alone does not destroy a message. So a walk that would destroy it
//! also records the request on the row ([`removal_requested`]), and "Empty
//! Trash" marks each row of the trash. An undelete takes the request back.
//! The reconnect flush reads only open folders, and "Empty Trash" closes the
//! trash again. Thus a refresh of the folder also sends the requests.
//!
//! The request can wait for a long time. Another client can take the message
//! out of the trash and delete it again, which only asks for the trash. So a
//! message that another client changed after the user saw it is not destroyed:
//! its row shows again (`changed_since_request`). If another mailbox has the message
//! too, the removal destroys nothing, so it goes out. The change can also be a write of
//! this client that got no answer.
//!
//! The request keeps the state for this question ([`removal_state`]). A later
//! listing moves the state of the folder, also after a failed try, and then
//! hides the change. The state is that of the last listing, or the one after
//! the writes of this client that directly follow it.
//!
//! ## A move into this folder that waits elsewhere
//!
//! The folder can have a message already when the user moves the same message into it
//! offline. Only the row of the other folder carries that move. It goes out before the
//! removal here, because it would put the message back later (`land_late_filings`).
//!
//! After an offline "Empty Trash", the walk of the other folder can send the move first.
//! That is a change after the request, so the message shows again and is not destroyed.
//!
//! ## A keyword change of a message that moves into the trash
//!
//! "Expunge" can come before a synchronisation, and a synchronisation can fail to send a
//! star. So this walk sends the keywords first (`push_before_removal`). If they do not
//! land, the message stays until the next walk. A walk that can destroy sends none: the
//! write would look like a change by another client.
//!
//! ## A deleted row that waits for a filing
//!
//! With no trash, or in the trash, the user can delete and expunge a message whose row
//! waits for a copy, or for the filing that brings it here. This walk only records the
//! request on that row. The walk after the filing sends the removal. The filing itself is
//! a write of this client, so it does not take the request back (`follow_own_filing`). If
//! the server refuses the filing, the message shows again, because it can be the only one.
//!
//! ## A row that is `CAMEL_MESSAGE_DELETED` for a different reason
//!
//! [`crate::transfer`] also sets this mark, to hide the source row of a
//! queued move while it waits for its own walk. Such a row still has a
//! [`crate::message_info::pending_filing`]; this walk's work list skips it,
//! also in the trash, so "Expunge" or "Empty Trash" never destroys a message
//! that is only mid-move.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};

use eds_sys::compat::{summary_dup_uids, summary_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CamelFolder, CamelFolderClass, CamelFolderSummary, CamelMessageInfo,
    camel_folder_changed, camel_folder_get_folder_summary, camel_folder_get_full_name,
    camel_folder_summary_get, camel_folder_summary_get_deleted_count, camel_message_info_get_dirty,
    camel_message_info_get_flags, camel_message_info_set_flags,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, gboolean, gchar};
use jmap_backend_core::cancel::observe;
use jmap_backend_core::error::set_raw_gerror;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard_bool;
use jmap_mail_sync::{FolderRole, Wanted};
use jmap_proto::{Id, State};

use crate::changes::Changes;
use crate::connect::StoreError;
use crate::failures::Failures;
use crate::folder::{JmapFolder, parent_store};
use crate::junk::JunkWalk;
use crate::message_info::{
    move_removal_state, pending_filing, removal_requested, removal_state, request_removal,
    take_deletion_off,
};
use crate::refresh::{Origin, forget_saved_state, settle_origin};
use crate::store::JmapStore;
use crate::summary::{remove_settled_row, summary_origin, summary_state};
use crate::synchronize::{one_change_can_cause, push_before_removal, save_rows};
use crate::transfer::{
    deleted_in, land_late_filings, land_other_arrivals, note_no_answer_for, waits_for_upload,
};

/// Installs the folder's expunge vfunc on a class whose first member is a
/// `CamelFolderClass`.
///
/// # Safety
///
/// `class` must point to an initialized class struct whose first member is a
/// `CamelFolderClass`. All descendants of `CamelFolder` agree with this.
pub unsafe fn install_vfuncs(class: *mut CamelFolderClass) {
    // SAFETY: the contract above.
    let vfuncs = unsafe { &mut *class };
    vfuncs.expunge_sync = Some(expunge_sync);
}

/// Removes the messages in this folder that the user marked deleted.
///
/// Returns `TRUE` if nothing failed. Otherwise it sets the error and returns
/// `FALSE` (the Camel convention).
unsafe extern "C" fn expunge_sync(
    folder: *mut CamelFolder,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: the Camel contract for the vfunc: a valid instance of this type,
    // and an out-parameter that is NULL or writable and currently NULL.
    unsafe {
        guard_bool("expunge_sync", error, || {
            // SAFETY: Camel keeps its cancellable alive for the full call, so it
            // outlives this observation. The observation stops every request
            // below when the user clicks Stop.
            let _cancel = observe(cancellable);
            let mut failures = Failures::default();
            expunge_folder(folder, Walk::Expunge, &HashSet::new(), &mut failures);
            match failures.report(folder) {
                None => GTRUE,
                Some(problem) => {
                    // SAFETY: `to_gerror` gives an owned GError. The contract
                    // of this function makes `error` agree with the contract of
                    // `set_raw_gerror`.
                    set_raw_gerror(error, problem.to_gerror());
                    GFALSE
                }
            }
        })
    }
}

/// Which call walks the folder. The trash decides what each one removes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Walk {
    /// `expunge_sync`: "Expunge" and "Empty Trash". In the trash, every row goes.
    Expunge,
    /// `synchronize_sync` with `expunge` set: only the marked rows go.
    Synchronize,
    /// `synchronize_sync` without `expunge`: marked rows outside the trash move
    /// into it. Only a removal that an earlier walk could not send is destroyed.
    FileInTrash,
    /// `refresh_info_sync`: only the removals that an earlier walk could not send.
    Requested,
}

/// Sends the removals that wait on rows, before a refresh lists the folder.
///
/// A row that fails keeps its request, and the refresh continues.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`, and `summary` at its summary.
pub(crate) unsafe fn send_requested_removals(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
) {
    // The count makes the usual refresh cheap: the walk reads each row.
    // SAFETY: the contract above.
    unsafe {
        if camel_folder_summary_get_deleted_count(summary) == 0 {
            return;
        }
        let mut failures = Failures::default();
        if let Err(problem) = walk_rows(folder, Walk::Requested, &HashSet::new(), &mut failures) {
            tracing::debug!(%problem, "a removal waits");
        }
    }
}

/// Walks the summary, removes the marked messages, and adds each failure to
/// `failures`.
///
/// Two Camel paths call this: the vfunc above ("Expunge" and "Empty Trash"),
/// and `synchronize_sync` in [`crate::synchronize`]. Evolution sets its
/// `expunge` argument when it closes a folder on an account that expunges on
/// exit.
///
/// If the account has a mailbox with the `trash` role, this follows IMAPX with
/// a real trash. A marked message outside the trash moves into the trash, and
/// a destroy occurs only in the trash. If not, a marked message is destroyed.
///
/// `refused` has the rows whose upload the server refused for good.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
pub(crate) unsafe fn expunge_folder(
    folder: *mut CamelFolder,
    walk: Walk,
    refused: &HashSet<CString>,
    failures: &mut Failures,
) {
    // SAFETY: the contract above.
    if let Err(problem) = unsafe { walk_rows(folder, walk, refused, failures) } {
        failures.add(problem);
    }
    // SAFETY: as above.
    let summary = unsafe { camel_folder_get_folder_summary(folder) };
    if failures.any() && !summary.is_null() {
        // The failed change waits on its row, also a keyword change from before this walk. A
        // crash before the next save would lose it.
        // SAFETY: the live summary of the folder.
        unsafe { save_rows(summary) };
    }
}

/// The walk of [`expunge_folder`]. `failures` gets the refusal of each message,
/// and an error means that the walk stopped.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
unsafe fn walk_rows(
    folder: *mut CamelFolder,
    walk: Walk,
    refused: &HashSet<CString>,
    failures: &mut Failures,
) -> Result<(), StoreError> {
    // SAFETY: the contract above.
    let summary = unsafe { camel_folder_get_folder_summary(folder) };
    if summary.is_null() {
        // SAFETY: as above.
        return Err(StoreError::NoFolder(unsafe { name_of(folder) }));
    }
    // SAFETY: as above, and the live summary of the folder.
    if matches!(unsafe { settle_origin(folder, summary) }, Origin::Unsettled) {
        return Ok(());
    }
    // Clone the mailbox and its owner. A borrow would stay alive across all
    // requests of the walk, and the store below is borrowed from the same
    // instance graph.
    // SAFETY: as above. Camel calls the vfunc on an instance of this class.
    let found = unsafe { JmapFolder::borrow(folder) }
        .and_then(|info| info.mailbox().map(|mailbox| (mailbox, info.owner())));
    let (mailbox, owner) = match found {
        Some(found) => found,
        // SAFETY: as above.
        None => return Err(StoreError::NoFolder(unsafe { name_of(folder) })),
    };
    // SAFETY: as above. `rows` copies the uids out of the Camel array before
    // the walk uses them.
    let (found, filed) = unsafe { rows(folder, summary) };
    let (mut marked, unmarked): (Vec<_>, Vec<_>) =
        found.into_iter().partition(|(_, expunge)| *expunge);
    let filed = match walk {
        Walk::Expunge | Walk::Synchronize => filed,
        Walk::FileInTrash | Walk::Requested => Vec::new(),
    };
    // SAFETY: a live summary and a NUL-terminated uid.
    let requested = |uid: &CStr| unsafe { is_requested(summary, uid) };
    if walk == Walk::Requested {
        marked.retain(|(uid, _)| requested(uid));
    }
    if marked.is_empty() && filed.is_empty() && walk != Walk::Expunge {
        // Evolution synchronises each folder when it closes it. This case
        // must make no request.
        return Ok(());
    }
    // SAFETY: as above. The folder holds a reference to its store for the walk.
    let Some(store) = (unsafe { parent_store(folder) }) else {
        return Err(StoreError::Disconnected);
    };

    // A failed listing gives an error, not "no trash": a destroy that the
    // trash would have prevented loses mail. `mailbox` can be a mailbox of
    // a shared account merged into this account's folder tree
    // (`FolderTree::merge_shared`); the trash that matters is then that
    // account's own, not this store's (ROADMAP item 179(d)). `owner` comes
    // from the folder Camel opened, not a fresh lookup by mailbox id: a
    // mailbox id is unique in one account only, and a lookup by id alone
    // (`FolderTree::owning_account`) can find the wrong account.
    let tree = store.folders(0)?;
    let trash = match &owner {
        Some(owner) => tree.shared_role(owner, FolderRole::Trash),
        None => tree.role(FolderRole::Trash),
    }
    .map(|trash| trash.id.clone());
    let in_trash = trash.as_ref() == Some(&mailbox);
    let destroys = trash.is_none() || in_trash;
    // A mark with no request does not destroy a message.
    let only_requested = destroys && matches!(walk, Walk::FileInTrash | Walk::Requested);
    let work = match walk {
        Walk::Expunge if in_trash => marked.into_iter().chain(unmarked).collect(),
        _ => marked,
    };
    let move_into = trash.filter(|_| !in_trash);

    let mut changes = Changes::new();
    let mut offline = false;
    let mut changed = HashSet::new();
    if destroys && walk != Walk::Expunge {
        // SAFETY: the live summary of the folder.
        match unsafe { changed_since_request(store, summary, owner.as_ref(), in_trash, &work) } {
            // Offline: each request stays on its row.
            Err(StoreError::Disconnected) if only_requested => return Ok(()),
            Ok(found) => changed = found,
            Err(StoreError::Disconnected) => offline = true,
            Err(problem) => return Err(problem),
        }
    }
    // The user can undelete or move a row during an earlier request.
    let wanted = |uid: &CStr, marked: bool| {
        // SAFETY: a live summary and a NUL-terminated uid.
        !marked
            || unsafe { user_deletion(summary, uid.as_ptr()) } == Some(true)
                && (!only_requested || requested(uid))
    };
    // SAFETY: the live summary of the folder.
    let seen = unsafe { summary_state(summary) }.map(|since| {
        // SAFETY: as above.
        let origin = unsafe { summary_origin(summary) };
        store.state_after_own_writes(origin.as_deref(), owner.as_ref(), &since)
    });
    let mut waiting = false;
    let mut wait = |uid: &CStr, marked: bool| {
        // SAFETY: a live summary and a NUL-terminated uid.
        waiting |= unsafe {
            match destroys {
                true => send_later(summary, uid, marked, seen.as_ref()),
                false => is_unsaved(summary, uid),
            }
        };
    };
    if destroys {
        filed.iter().for_each(|uid| wait(uid, true));
    }
    let limit = store.changes_per_request();
    // The row goes with the message, and it is the only record of an unsent keyword.
    let mut unsent = HashSet::new();
    if move_into.is_some() && !store.is_connected() {
        offline = true;
    } else if move_into.is_some() {
        let uids: Vec<_> = (work.iter())
            .filter(|(uid, marked)| wanted(uid, *marked))
            .map(|(uid, _)| uid.clone())
            .collect();
        // SAFETY: `folder` is live by the contract above, with its live summary.
        unsent = unsafe { push_before_removal(folder, summary, &uids, failures) };
    }
    let mut copies = match walk {
        Walk::Requested => JunkWalk::of_refresh(),
        _ => JunkWalk::default(),
    };
    let mut work = work.into_iter();
    if offline {
        // A connect after the question must not send a removal without it.
        work.by_ref()
            .filter(|(uid, marked)| wanted(uid, *marked))
            .for_each(|(uid, marked)| wait(&uid, marked));
    }
    loop {
        let mut batch: Vec<(Id, bool)> = Vec::new();
        while batch.len() < limit
            && let Some((uid, marked)) = work.next()
        {
            // A uid that is not valid UTF-8 cannot go to the server. Its row
            // stays marked deleted, because this function removes a row only
            // after the server write.
            let Ok(text) = uid.to_str() else { continue };
            if !wanted(&uid, marked) {
                continue;
            }
            if unsent.contains(&uid) {
                wait(&uid, marked);
                continue;
            }
            // SAFETY: a live summary and a NUL-terminated uid.
            if !unsafe { waits_for_upload(summary, &uid) } {
                // A move into this folder that waits elsewhere would put the message back.
                // SAFETY: `folder` is live by the contract above, with its live summary.
                let mut landed = unsafe { land_late_filings(&mut copies, folder, summary, &uid) };
                if landed.is_ok() && destroys && store.is_connected() {
                    // SAFETY: as above.
                    landed = unsafe { land_other_arrivals(&mut copies, folder, &uid) };
                }
                match landed {
                    Ok(()) => {}
                    Err(StoreError::Disconnected) => {
                        wait(&uid, marked);
                        continue;
                    }
                    Err(problem) => {
                        failures.add(problem);
                        continue;
                    }
                }
                batch.push((Id::new(text), marked));
                continue;
            }
            // The bytes on this computer are the only copy. The next synchronise uploads
            // the message, and then it moves into the trash.
            let uploads = !refused.contains(&uid) && store.still_too_large(text).is_none();
            if !store.is_connected() || (move_into.is_some() && uploads) {
                wait(&uid, marked);
                continue;
            }
            // The server does not know a message that waits for its upload.
            // SAFETY: a live summary and a NUL-terminated uid.
            if unsafe { remove_settled_row(summary, &uid) } {
                changes.remove(text);
                // SAFETY: `folder` is live by the contract above.
                let queue = unsafe { JmapFolder::borrow(folder) }
                    .and_then(JmapFolder::pending_append_cache);
                if let Some(queue) = queue {
                    queue.remove(text);
                }
            }
        }
        if batch.is_empty() {
            break;
        }
        let is_marked = |uid: &Id| batch.iter().any(|(other, marked)| other == uid && *marked);
        let no_answer = |uids: &[Id], problem: &StoreError| {
            if problem.can_have_landed() {
                let rows: Vec<_> = (uids.iter())
                    .filter_map(|uid| CString::new(uid.as_str()).ok())
                    .collect();
                // SAFETY: the live summary of the folder.
                unsafe { note_no_answer_for(summary, rows.iter().map(CString::as_c_str)) };
            }
        };
        let mut settle = |uid: &Id, gone: Result<(), StoreError>| match gone {
            // The message left this mailbox, or the account has no such message.
            // In both cases the folder does not contain it, so remove the row.
            Ok(()) | Err(StoreError::NoMessage(_)) => {
                let Ok(row) = CString::new(uid.as_str()) else {
                    return;
                };
                // SAFETY: a live summary and a NUL-terminated uid.
                let removed = unsafe {
                    // The state leaves the disk before the row, for a crash
                    // between the two.
                    if gone.is_err() {
                        forget_saved_state(summary);
                    }
                    remove_settled_row(summary, &row)
                };
                if removed {
                    changes.remove(uid.as_str());
                }
            }
            // Offline: the row keeps its removal for a later walk (the module
            // doc). This is not a failure: the user's Expunge or Empty Trash
            // succeeds locally, the same as a keyword change left for later.
            Err(StoreError::Disconnected) => {
                if let Ok(row) = CString::new(uid.as_str()) {
                    wait(&row, is_marked(uid));
                }
            }
            Err(problem) => {
                no_answer(std::slice::from_ref(uid), &problem);
                if walk != Walk::Requested
                    && problem.refuses_retry()
                    && let Ok(row) = CString::new(uid.as_str())
                {
                    // SAFETY: a live summary and a NUL-terminated uid.
                    unsafe { undelete(summary, &row) };
                }
                failures.add(problem);
            }
        };
        let still_wanted = |uid: &Id| match CString::new(uid.as_str()) {
            Ok(row) if !wanted(&row, is_marked(uid)) => Wanted::No,
            Ok(row) if changed.contains(&row) => Wanted::IfElsewhere,
            Ok(_) => Wanted::Yes,
            Err(_) => Wanted::No,
        };
        // A changed message that no other mailbox has: the user sees it again.
        let keep = |uid: &Id| {
            if let Ok(row) = CString::new(uid.as_str())
                && changed.contains(&row)
            {
                // SAFETY: a live summary and a NUL-terminated uid.
                unsafe { undelete(summary, &row) };
            }
        };
        let uids: Vec<Id> = batch.iter().map(|(uid, _)| uid.clone()).collect();
        let (trash, owner) = (move_into.as_ref(), owner.as_ref());
        match store.remove_messages(&uids, &mailbox, trash, owner, still_wanted) {
            Ok(outcomes) => {
                for (uid, gone) in std::iter::zip(&uids, outcomes) {
                    match gone {
                        Some(gone) => settle(uid, gone),
                        None => keep(uid),
                    }
                }
            }
            Err(problem) if uids.len() > 1 && one_change_can_cause(&problem) => {
                tracing::debug!(%problem, "the server refused the request, removing each message alone");
                for uid in &uids {
                    let alone = std::slice::from_ref(uid);
                    match store.remove_messages(alone, &mailbox, trash, owner, still_wanted) {
                        Ok(outcomes) => match outcomes.into_iter().next().flatten() {
                            Some(gone) => settle(uid, gone),
                            None => keep(uid),
                        },
                        Err(problem) => settle(uid, Err(problem)),
                    }
                }
            }
            Err(StoreError::Disconnected) => {
                for uid in &uids {
                    settle(uid, Err(StoreError::Disconnected));
                }
            }
            // One error for the full request: each row stays.
            Err(problem) => {
                no_answer(&uids[1..], &problem);
                settle(&uids[0], Err(problem));
            }
        }
    }

    // A crash before the next save would lose a removal that the user sees.
    if waiting {
        // SAFETY: the live summary of the folder.
        unsafe { save_rows(summary) };
    }

    // This updates an open message list. The summary rows supply only the next
    // message list.
    if !changes.is_empty() {
        // SAFETY: a live folder, and a change info this owns for the call.
        unsafe { camel_folder_changed(folder, changes.as_ptr()) };
    }

    Ok(())
}

/// Returns the uid of each row that this walk can touch, and if the user
/// marked the row deleted. The second list has the rows that the user marked, and that
/// wait for a filing first.
///
/// This walks the full summary, not the changed list (the module docs tell
/// why). It copies the uids before the walk, because the walk removes rows from
/// the summary that the array describes.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn rows(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
) -> (Vec<(CString, bool)>, Vec<CString>) {
    // SAFETY: the contract above. `summary_dup_uids` returns an array that the
    // caller owns and frees with `summary_free_uids`. The array holds its own
    // reference to each uid in it.
    unsafe {
        let rows = summary_dup_uids(summary);
        if rows.is_null() {
            return (Vec::new(), Vec::new());
        }
        let (mut uids, mut filed) = (Vec::new(), Vec::new());
        for index in 0..(*rows).len {
            let uid: *const gchar = (*rows).pdata.add(index as usize).read().cast();
            if uid.is_null() {
                continue;
            }
            let text = CStr::from_ptr(uid);
            match user_deletion(summary, uid) {
                Some(deleted) => uids.push((text.to_owned(), deleted)),
                None if deleted_in(folder, text).is_some() && !waits_for_upload(summary, text) => {
                    filed.push(text.to_owned());
                }
                None => {}
            }
        }
        summary_free_uids(rows);
        (uids, filed)
    }
}

/// Tells if the row for `uid` is a user deletion, or `None` if this walk must
/// not touch the row.
///
/// A row with a pending filing waits for its own move or copy to land. Its
/// `CAMEL_MESSAGE_DELETED` only hides it (the module doc tells why). "Empty
/// Trash" must not destroy it either, so the walk leaves it alone.
///
/// A concurrent refresh can remove a row after the uid array is copied. The
/// walk does not touch such a row.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary` and `uid` be
/// NUL-terminated.
pub(crate) unsafe fn user_deletion(
    summary: *mut CamelFolderSummary,
    uid: *const gchar,
) -> Option<bool> {
    // SAFETY: the contract above. `summary_get` returns a reference that this
    // function owns. The drop of `info` at the end of the scope releases it.
    unsafe {
        let info = Owned::from_raw(camel_folder_summary_get(summary, uid))?;
        if pending_filing(info.as_ptr()).is_some() {
            return None;
        }
        Some(camel_message_info_get_flags(info.as_ptr()) & CAMEL_MESSAGE_DELETED != 0)
    }
}

/// The rows whose waiting removal is about a message that changed after the user saw
/// it, or each such row if the server cannot tell.
///
/// A message that is new since then is an upload of this folder, and is not in the set.
/// With no trash, a removal of this client from another folder does not count: the user
/// expunged the message there too. In the trash, that removal can be a later deletion,
/// which only asks for the trash.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn changed_since_request(
    store: &JmapStore,
    summary: *mut CamelFolderSummary,
    owner: Option<&Id>,
    in_trash: bool,
    rows: &[(CString, bool)],
) -> Result<HashSet<CString>, StoreError> {
    let mut found = HashSet::new();
    // SAFETY: the contract above, and NUL-terminated uids.
    unsafe {
        // Usually one state: the requests of one "Empty Trash" share it.
        let mut waiting: HashMap<Option<State>, Vec<&CStr>> = HashMap::new();
        for (uid, _) in rows {
            if is_requested(summary, uid) && !waits_for_upload(summary, uid) {
                waiting
                    .entry(requested_state(summary, uid))
                    .or_default()
                    .push(uid);
            }
        }
        let origin = summary_origin(summary);
        for (mut seen, uids) in waiting {
            let mut filed = HashSet::new();
            if let Some(since) = seen.as_mut().filter(|_| !in_trash) {
                (*since, filed) = store.own_writes_after(origin.as_deref(), owner, since);
            }
            let changed = match seen {
                Some(since) => store.updated_since(owner, &since)?,
                None if store.is_connected() => None,
                None => return Err(StoreError::Disconnected),
            };
            for uid in uids {
                let Ok(text) = uid.to_str() else { continue };
                let id = Id::new(text);
                if !filed.contains(&id) && changed.as_ref().is_some_and(|ids| !ids.contains(&id)) {
                    continue;
                }
                found.insert(uid.to_owned());
            }
        }
    }
    Ok(found)
}

/// Takes the deleted mark, and with it the request, off the row for `uid`. Returns
/// whether the row had it.
///
/// The mark of a row with a pending filing stays: it hides a queued move.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn undelete(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        if user_deletion(summary, uid.as_ptr()) != Some(true) {
            return false;
        }
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            .is_some_and(|info| take_deletion_off(info.as_ptr()))
    }
}

/// Whether the row for `uid` holds a removal that waits for a connection.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn is_requested(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            .is_some_and(|info| removal_requested(info.as_ptr()))
    }
}

/// The state that the waiting removal of the row is about ([`removal_state`]).
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn requested_state(summary: *mut CamelFolderSummary, uid: &CStr) -> Option<State> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let info = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))?;
        removal_state(info.as_ptr())
    }
}

/// Moves the state of a waiting removal past a filing of the same message that this client
/// just sent. The filing is then no change of another client ([`changed_since_request`]).
///
/// The state stays if another client changed something between the two.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary` and `info` at a live row of it.
pub(crate) unsafe fn follow_own_filing(
    store: &JmapStore,
    summary: *mut CamelFolderSummary,
    owner: Option<&Id>,
    info: *mut CamelMessageInfo,
) {
    // SAFETY: the contract above.
    unsafe {
        if let Some(since) = removal_state(info) {
            let origin = summary_origin(summary);
            let seen = store.state_after_own_writes(origin.as_deref(), owner, &since);
            move_removal_state(info, seen);
        }
    }
}

/// Keeps the removal of the row for a later walk. Returns whether the row
/// holds a new request.
///
/// `marked` tells that the user marked the row. Such a row gets no new mark,
/// because the user can undelete it at any time. "Empty Trash" marks the others.
/// `seen` is the state for [`removal_state`].
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn send_later(
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    marked: bool,
    seen: Option<&State>,
) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) else {
            return false;
        };
        if !marked {
            camel_message_info_set_flags(
                info.as_ptr(),
                CAMEL_MESSAGE_DELETED,
                CAMEL_MESSAGE_DELETED,
            );
        }
        request_removal(info.as_ptr(), seen.cloned())
    }
}

/// Whether the summary database does not hold the present state of the row.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
unsafe fn is_unsaved(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            .is_some_and(|info| camel_message_info_get_dirty(info.as_ptr()) != GFALSE)
    }
}

/// Returns the full name of the folder, for an error message.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn name_of(folder: *mut CamelFolder) -> String {
    // SAFETY: the accessor returns a string that the folder owns and that
    // outlives the call. `read_string` copies it.
    unsafe { read_string(camel_folder_get_full_name(folder)).unwrap_or_default() }
}
