// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Files a message when the user marks it as junk or as not junk.
//!
//! Camel only sets a flag on the row. [`file_marked_row`] finds that flag in
//! the walk that sends the changes of a folder, and gives the row the same
//! filing as a drag ([`crate::transfer`]). The filing and the keyword go in
//! one `Email/set`, because a server trains its spam filter for each update.
//!
//! A junk mark that came from the server moves nothing. A move needs a click
//! ([`JunkClick`]), or a junk flag that the server does not have, which a
//! filter rule of the user can set.

use std::ffi::{CStr, CString};
use std::sync::Arc;

use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_JUNK, CAMEL_STORE_FOLDER_INFO_REFRESH, CamelFolder,
    CamelFolderSummary, CamelMessageInfo, camel_folder_changed, camel_folder_get_folder_summary,
    camel_folder_summary_get, camel_folder_summary_save, camel_folder_summary_touch,
    camel_message_info_get_flags,
};
use glib_sys::{GError, g_clear_error};
use jmap_backend_core::owned::Owned;
use jmap_mail_sync::{
    Filing, FolderInfo, FolderRole, FolderTree, KeywordChange, is_synthetic_folder_id,
};
use jmap_proto::Id;

use crate::changes::Changes;
use crate::connect::StoreError;
use crate::folder::{JmapFolder, follow_junk_setting, parent_store};
use crate::message_info::{
    JunkClick, can_miss, has_late_filing, junk_click, junk_origin, note_unsure_junk,
    pending_append, pending_filing, row_keywords, server_keywords, set_can_miss,
    swap_pending_filing, take_deletion_off, undo_junk_mark,
};
use crate::refresh::forget_saved_state;
use crate::settings::JunkFolders;
use crate::store::JmapStore;
use crate::summary::{remove_settled_row, settled_elsewhere};
use crate::synchronize::permitted_by_rights;
use crate::transfer::{
    Filed, Mark, Replay, arrive, arrived_here, deleted_in, join_other_filings, keep_returned,
    land_late_filings, left_here, mailbox_of, move_out_of, open_folder, queue_filing,
    replay_filing, send_waiting_first, wait_for_return,
};

/// What [`file_marked_row`] did with a row.
pub(crate) enum Marked {
    /// No mark of the user moves this row.
    Plain,
    /// The row has a filing, which is sent or waits.
    Filed {
        /// Whether the caller removes the row.
        remove: bool,
        failure: Option<StoreError>,
    },
}

/// The junk mailboxes of one account.
struct Places<'a> {
    tree: &'a FolderTree,
    owner: Option<&'a Id>,
    settings: &'a JunkFolders,
}

impl<'a> Places<'a> {
    /// The Junk folder of the settings.
    fn chosen(&self) -> Option<&'a FolderInfo> {
        self.settings
            .use_junk
            .then(|| self.at(self.settings.junk.as_ref()))
            .flatten()
    }

    fn role(&self, role: FolderRole) -> Option<&'a FolderInfo> {
        match self.owner {
            Some(owner) => self.tree.shared_role(owner, role),
            None => self.tree.role(role),
        }
    }

    /// The folder of a setting, if it is in the account of the message.
    fn at(&self, path: Option<&String>) -> Option<&'a FolderInfo> {
        self.tree.find(path?).filter(|folder| {
            folder.account_id.as_ref() == self.owner && !is_synthetic_folder_id(&folder.id)
        })
    }

    /// The mailbox with the role also stands in for a renamed folder.
    fn junk(&self) -> Option<&'a FolderInfo> {
        self.chosen().or_else(|| self.role(FolderRole::Junk))
    }

    fn is_junk(&self, mailbox: &Id) -> bool {
        [self.chosen(), self.role(FolderRole::Junk)]
            .into_iter()
            .flatten()
            .any(|folder| folder.id == *mailbox)
    }

    /// The folder of the setting, else `origin`, else the inbox.
    fn not_junk(&self, origin: Option<&Id>) -> Option<&'a FolderInfo> {
        let setting = match self.settings.use_not_junk {
            true => self.at(self.settings.not_junk.as_ref()),
            false => None,
        };
        let origin = origin.and_then(|origin| self.tree.by_id_in_account(origin, self.owner));
        [setting, origin, self.role(FolderRole::Inbox)]
            .into_iter()
            .flatten()
            .find(|folder| !self.is_junk(&folder.id) && folder.may_add_items != Some(false))
    }
}

/// A folder that is not the folder of the walk, and what changed in it.
struct OtherFolder {
    mailbox: Id,
    owner: Option<Id>,
    /// `None` if the folder does not open, for example offline.
    folder: Option<Owned<CamelFolder>>,
    changes: Changes,
}

/// The state of one walk over the rows of a folder: the settings, and the
/// other folders it changed. The drop saves and announces those folders once.
#[derive(Default)]
pub(crate) struct JunkWalk {
    settings: Option<Arc<JunkFolders>>,
    refreshed: bool,
    others: Vec<OtherFolder>,
    /// The other folders of the account that were listed before, open
    /// for this walk. `None` until a removal needs them.
    pub(crate) cached: Option<Vec<Owned<CamelFolder>>>,
    in_refresh: bool,
    /// The filings that landed, for [`crate::transfer::settle_other_rows`].
    pub(crate) landed: Vec<(CString, Filing)>,
}

impl JunkWalk {
    /// The walk of a refresh, which has no way to tell the user of a problem.
    /// It leaves a refused mark for the next synchronisation.
    pub(crate) fn of_refresh() -> Self {
        Self {
            settings: None,
            refreshed: false,
            others: Vec::new(),
            cached: None,
            in_refresh: true,
            landed: Vec::new(),
        }
    }

    /// Ends a mark that the account refused with `problem`.
    ///
    /// # Safety
    ///
    /// `row` must be a live row.
    unsafe fn give_up(&self, row: *mut CamelMessageInfo, problem: StoreError) -> StoreError {
        if !self.in_refresh {
            // SAFETY: the contract above. The message stays, so it must show.
            unsafe { undo_junk_mark(row) };
        }
        problem
    }

    fn settings(&mut self, store: &JmapStore) -> Arc<JunkFolders> {
        Arc::clone(
            self.settings
                .get_or_insert_with(|| Arc::new(store.junk_folders())),
        )
    }

    /// The folder tree. One walk lists it again at most once for a missing
    /// Junk folder.
    fn tree(&mut self, store: &JmapStore) -> Result<Arc<FolderTree>, StoreError> {
        let tree = store.folders(0)?;
        let settings = self.settings(store);
        let found = |path: &String| tree.find(path).is_some();
        if self.refreshed || !settings.use_junk || settings.junk.as_ref().is_none_or(found) {
            return Ok(tree);
        }
        self.refreshed = true;
        store.folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
    }

    /// The folder of `mailbox` in the store of `folder`, open for this walk.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    unsafe fn other(
        &mut self,
        folder: *mut CamelFolder,
        mailbox: &Id,
        owner: Option<&Id>,
    ) -> Option<(*mut CamelFolder, &mut Changes)> {
        let known =
            |other: &OtherFolder| other.mailbox == *mailbox && other.owner.as_ref() == owner;
        let index = match self.others.iter().position(known) {
            Some(index) => index,
            None => {
                self.others.push(OtherFolder {
                    mailbox: mailbox.clone(),
                    owner: owner.cloned(),
                    // SAFETY: the contract above.
                    folder: unsafe { open_folder(folder, mailbox, owner) },
                    changes: Changes::new(),
                });
                self.others.len() - 1
            }
        };
        let other = &mut self.others[index];
        Some((other.folder.as_ref()?.as_ptr(), &mut other.changes))
    }

    /// Gives the destination of `filing` a row for the message, a clone of
    /// the row in `folder`. `waits` tells whether the filing is still to send.
    /// Returns whether the destination folder is open.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder` and `summary` at its summary.
    pub(crate) unsafe fn arrive(
        &mut self,
        folder: *mut CamelFolder,
        summary: *mut CamelFolderSummary,
        uid: &CStr,
        filing: &Filing,
        waits: bool,
    ) -> bool {
        // SAFETY: the contract above, and an open folder is live for the walk.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            let Some((target, _)) = self.other(folder, filing.into_mailbox(), owner.as_ref())
            else {
                return false;
            };
            let origin = match follow_junk_setting(target) {
                true => mailbox_of(folder),
                false => None,
            };
            let added = arrive(summary, target, uid, filing, waits, origin);
            if !added && waits {
                drop_reverse(target, uid, filing);
            }
            if added
                && let Ok(text) = uid.to_str()
                && let Some((_, changes)) =
                    self.other(folder, filing.into_mailbox(), owner.as_ref())
            {
                changes.add(text);
            }
        }
        true
    }

    /// Whether the user deleted the message in the folder of `mailbox`.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    unsafe fn deleted_there(&mut self, folder: *mut CamelFolder, uid: &CStr, mailbox: &Id) -> bool {
        // SAFETY: the contract above, and an open folder is live for the walk.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            self.other(folder, mailbox, owner.as_ref())
                .is_some_and(|(target, _)| deleted_in(target, uid).is_some())
        }
    }

    /// Takes back a deletion of the user in the folder of `mailbox`, and with it a removal
    /// that waits: a later mark brought the message there again.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    unsafe fn undelete(&mut self, folder: *mut CamelFolder, uid: &CStr, mailbox: &Id) {
        // SAFETY: the contract above, and an open folder is live for the walk.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            if let Some((target, changes)) = self.other(folder, mailbox, owner.as_ref())
                && let Some(row) = deleted_in(target, uid)
            {
                take_deletion_off(row.as_ptr());
                changes.change(&uid.to_string_lossy());
            }
        }
    }

    /// The queued move of the message out of the folder of `mailbox`.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    unsafe fn moved_out_there(
        &mut self,
        folder: *mut CamelFolder,
        uid: &CStr,
        mailbox: &Id,
    ) -> Option<Filing> {
        // SAFETY: the contract above, and an open folder is live for the walk.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            let (target, _) = self.other(folder, mailbox, owner.as_ref())?;
            move_out_of(target, uid)
        }
    }

    /// Shows the row in the folder of `mailbox` again, and changes its older move `own`
    /// into a copy: a later mark brought the message there again.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    unsafe fn keep_returned(
        &mut self,
        folder: *mut CamelFolder,
        uid: &CStr,
        mailbox: &Id,
        own: &Filing,
    ) {
        // SAFETY: the contract above. `Owned` releases the reference of the row.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            let Some((target, changes)) = self.other(folder, mailbox, owner.as_ref()) else {
                return;
            };
            if let Some((_, row)) = row_with(target, uid, own) {
                // The newer move carries the newer mark.
                undo_junk_mark(row.as_ptr());
                changes.change(&uid.to_string_lossy());
            }
            let origin = match follow_junk_setting(target) {
                true => mailbox_of(folder),
                false => None,
            };
            keep_returned(target, uid, own, origin);
        }
    }

    /// Removes the row in the folder of `mailbox` that still carries `filing`.
    /// The request of the other row was the request of both.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    pub(crate) unsafe fn drop_twin(
        &mut self,
        folder: *mut CamelFolder,
        uid: &CStr,
        filing: &Filing,
        mailbox: &Id,
    ) {
        // SAFETY: the contract above. `row_with` gives a live summary.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            let Some((other, changes)) = self.other(folder, mailbox, owner.as_ref()) else {
                return;
            };
            if let Some((summary, _)) = row_with(other, uid, filing) {
                settled_elsewhere(summary, uid);
                if remove_settled_row(summary, uid)
                    && let Ok(text) = uid.to_str()
                {
                    changes.remove(text);
                }
            }
        }
    }

    /// Shows the source row of a refused filing again. The row keeps the junk
    /// mark, so the walk of its folder looks for a new destination.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    pub(crate) unsafe fn restore_twin(
        &mut self,
        folder: *mut CamelFolder,
        uid: &CStr,
        filing: &Filing,
        mailbox: &Id,
    ) {
        // SAFETY: the contract above. `row_with` gives a live row.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            let Some((other, _)) = self.other(folder, mailbox, owner.as_ref()) else {
                return;
            };
            if let Some((summary, row)) = row_with(other, uid, filing) {
                settled_elsewhere(summary, uid);
                if swap_pending_filing(row.as_ptr(), Some(filing), None).is_ok() {
                    take_deletion_off(row.as_ptr());
                    forget_saved_state(summary);
                }
            }
        }
    }

    /// Removes the destination row of a refused filing, as [`Self::drop_twin`].
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `JmapFolder`.
    pub(crate) unsafe fn drop_refused_twin(
        &mut self,
        folder: *mut CamelFolder,
        uid: &CStr,
        filing: &Filing,
    ) {
        let mailbox = filing.into_mailbox();
        // SAFETY: the contract above. `row_with` gives a live summary. The state
        // goes before the row, for a crash between the two.
        unsafe {
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            if let Some((other, _)) = self.other(folder, mailbox, owner.as_ref())
                && let Some((summary, _)) = row_with(other, uid, filing)
            {
                settled_elsewhere(summary, uid);
                forget_saved_state(summary);
            }
            self.drop_twin(folder, uid, filing, mailbox);
        }
    }
}

impl Drop for JunkWalk {
    fn drop(&mut self) {
        for other in &self.others {
            let Some(folder) = &other.folder else {
                continue;
            };
            // SAFETY: a live folder with its live summary, and an error
            // out-parameter that is writable and NULL.
            unsafe {
                let summary = camel_folder_get_folder_summary(folder.as_ptr());
                let mut error: *mut GError = std::ptr::null_mut();
                camel_folder_summary_touch(summary);
                camel_folder_summary_save(summary, &mut error);
                g_clear_error(&mut error);
                if !other.changes.is_empty() {
                    camel_folder_changed(folder.as_ptr(), other.changes.as_ptr());
                }
            }
        }
    }
}

/// The row of `uid` in `folder`, if it still carries `filing`.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn row_with(
    folder: *mut CamelFolder,
    uid: &CStr,
    filing: &Filing,
) -> Option<(*mut CamelFolderSummary, Owned<CamelMessageInfo>)> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        if summary.is_null() {
            return None;
        }
        let row = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))?;
        (pending_filing(row.as_ptr()).as_ref() == Some(filing)).then_some((summary, row))
    }
}

/// The move back, for a move in one account.
fn reverse_of(filing: &Filing) -> Option<Filing> {
    Some(Filing::moved_from_account(
        filing.into_mailbox().clone(),
        filing.origin_owner().cloned(),
        filing.out_of_mailbox()?.clone(),
    ))
}

/// Ends an older move of the row in `folder`, if it is the reverse of
/// `filing`. The message is in both mailboxes, so each folder has its own row.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn drop_reverse(folder: *mut CamelFolder, uid: &CStr, filing: &Filing) {
    let Some(reverse) = reverse_of(filing) else {
        return;
    };
    // SAFETY: the contract above. `row_with` gives a live row.
    unsafe {
        if let Some((summary, row)) = row_with(folder, uid, &reverse)
            && swap_pending_filing(row.as_ptr(), Some(&reverse), None).is_ok()
        {
            // The newer move carries the newer mark.
            undo_junk_mark(row.as_ptr());
            take_deletion_off(row.as_ptr());
            if can_miss(row.as_ptr()) {
                // Another step can end the newer move, so this row also files the message here.
                let here = filing.into_mailbox().clone();
                wait_for_return(summary, row.as_ptr(), Filing::copied_into(here));
            }
        }
    }
}

/// The junk change of the row and the server.
///
/// # Safety
///
/// `info` must be a live row.
unsafe fn unsent(info: *mut CamelMessageInfo) -> KeywordChange {
    // SAFETY: the contract above.
    unsafe {
        KeywordChange::between(
            &server_keywords(info).unwrap_or_default(),
            &row_keywords(info),
        )
    }
}

/// The mark of the user that moves the row, if it has one.
///
/// An unsent `$notjunk` with no click moves nothing: a row in the Junk folder
/// can have it from a click in another folder, before a drag.
/// An unsent `$junk` with no click moves nothing on a row that waits for a
/// filing: the flag came with the copy of another row.
///
/// # Safety
///
/// `info` must be a live row.
unsafe fn wish(info: *mut CamelMessageInfo) -> Option<JunkClick> {
    // SAFETY: the contract above.
    unsafe {
        let shows_junk = camel_message_info_get_flags(info) & CAMEL_MESSAGE_JUNK != 0;
        match junk_click(info) {
            Some(JunkClick::Junk) if shows_junk => Some(JunkClick::Junk),
            Some(JunkClick::NotJunk) if !shows_junk => Some(JunkClick::NotJunk),
            _ => (pending_filing(info).is_none() && unsent(info).marks_junk())
                .then_some(JunkClick::Junk),
        }
    }
}

/// Whether the row has a junk mark that is not settled.
///
/// # Safety
///
/// `info` must be a live row.
pub(crate) unsafe fn has_junk_mark(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above.
    unsafe {
        junk_click(info).is_some() || unsent(info).marks_junk() || unsent(info).marks_not_junk()
    }
}

/// Takes an unsent Not Junk mark off a row that the user drags into the Junk
/// folder. The drag is the newer of the two.
///
/// # Safety
///
/// `info` must be a live row.
pub(crate) unsafe fn drop_not_junk_mark(info: *mut CamelMessageInfo) {
    // SAFETY: the contract above.
    unsafe {
        if junk_click(info) == Some(JunkClick::NotJunk) || unsent(info).marks_not_junk() {
            undo_junk_mark(info);
        }
    }
}

/// Whether the rights of the mailbox keep the junk mark of this row local.
///
/// # Safety
///
/// `folder` must be a live `CamelFolder` and `info` a live row.
unsafe fn junk_change_refused(folder: *mut CamelFolder, info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above.
    let (change, permitted) = unsafe {
        let change = unsent(info);
        (change.clone(), permitted_by_rights(folder, change))
    };
    change.marks_junk() != permitted.marks_junk()
        || change.marks_not_junk() != permitted.marks_not_junk()
}

/// Files a row that the user marked as junk or as not junk, together with
/// the keyword.
///
/// Without a connection, the filing waits on the row as after a drag. An
/// error means that the message stays in this folder.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn file_marked_row(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> Result<Marked, StoreError> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    let Some(info) = (unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) })
    else {
        return Ok(Marked::Plain);
    };
    let row = info.as_ptr();
    // SAFETY: a live row and a live folder for the full call.
    let (wish, store, mailbox, owner) = unsafe {
        let instance = JmapFolder::borrow(folder);
        let Some(wish) = wish(row).filter(|_| pending_append(row).is_none()) else {
            return Ok(Marked::Plain);
        };
        let (Some(store), Some(mailbox)) =
            (parent_store(folder), instance.and_then(JmapFolder::mailbox))
        else {
            return Ok(Marked::Plain);
        };
        (wish, store, mailbox, instance.and_then(JmapFolder::owner))
    };
    let settings = walk.settings(store);
    // SAFETY: as above. The folder has the last word on the keywords.
    if !settings.use_junk || unsafe { junk_change_refused(folder, row) } {
        return Ok(Marked::Plain);
    }
    // SAFETY: as above.
    if let Some(filing) = unsafe { pending_filing(row).filter(|filing| left_here(folder, filing)) }
    {
        let tree = walk.tree(store)?;
        let places = Places {
            tree: &tree,
            owner: owner.as_ref(),
            settings: &settings,
        };
        let into_junk = filing.other_account().is_none() && places.is_junk(filing.into_mailbox());
        let taken_back = match wish {
            JunkClick::Junk => places.is_junk(&mailbox) && !into_junk,
            JunkClick::NotJunk => into_junk,
        };
        // Any other move out of this folder takes the mark with it.
        if taken_back {
            // SAFETY: as above.
            unsafe { cancel_filing(walk, folder, uid, row, &filing) };
        }
        return Ok(Marked::Plain);
    }
    // The trash has priority.
    // SAFETY: as above.
    if unsafe { camel_message_info_get_flags(row) } & CAMEL_MESSAGE_DELETED != 0 {
        return Ok(Marked::Plain);
    }

    let mut refused: Option<(Id, StoreError)> = None;
    loop {
        let tree = walk.tree(store)?;
        let places = Places {
            tree: &tree,
            owner: owner.as_ref(),
            settings: &settings,
        };
        let stuck = tree
            .by_id_in_account(&mailbox, owner.as_ref())
            .is_some_and(|folder| folder.may_remove_items == Some(false));
        if stuck || places.is_junk(&mailbox) != (wish == JunkClick::NotJunk) {
            return Ok(Marked::Plain);
        }
        let target = match wish {
            JunkClick::Junk => places.junk(),
            // SAFETY: a live row.
            JunkClick::NotJunk => places.not_junk(unsafe { junk_origin(row) }.as_ref()),
        };
        let Some(target) = target else {
            return match &settings.junk {
                // The user chose a folder that the account does not have.
                Some(path) if owner.is_none() && wish == JunkClick::Junk => {
                    // SAFETY: a live row.
                    Err(unsafe { walk.give_up(row, StoreError::NoFolder(path.clone())) })
                }
                _ => Ok(Marked::Plain),
            };
        };
        if target.may_add_items == Some(false) {
            return Ok(Marked::Plain);
        }
        if let Some((_, problem)) = refused.take_if(|(id, _)| *id == target.id) {
            // SAFETY: a live row.
            return Err(unsafe { walk.give_up(row, problem) });
        }

        // SAFETY: the contract above.
        match unsafe { refile(walk, folder, summary, uid, row, &target.id) }? {
            // The held listing can be old: look for a destination once more.
            Marked::Filed {
                remove: false,
                failure: Some(problem),
            } if problem.refuses_retry() => {
                if refused.is_some() {
                    // SAFETY: a live row.
                    return Err(unsafe { walk.give_up(row, problem) });
                }
                refused = Some((target.id.clone(), problem));
                store.folders(CAMEL_STORE_FOLDER_INFO_REFRESH)?;
            }
            filed => return Ok(filed),
        }
    }
}

/// Takes back a queued move out of this folder: the row shows again, and the
/// row in the other folder goes away. If the move got no answer, the server can
/// have it, so the row then waits for the move back.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `row` at the row of `uid`.
unsafe fn cancel_filing(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    uid: &CStr,
    row: *mut CamelMessageInfo,
    filing: &Filing,
) {
    // SAFETY: the contract above.
    unsafe {
        let back = match can_miss(row) && filing.other_account().is_none() {
            true => reverse_of(filing),
            false => None,
        };
        let waits = back.is_some();
        if swap_pending_filing(row, Some(filing), back).is_ok() {
            if waits {
                set_can_miss(row, false);
                note_unsure_junk(row);
            }
            take_deletion_off(row);
            walk.drop_twin(folder, uid, filing, filing.into_mailbox());
        }
    }
}

/// Moves the row into `target`, or lets the move wait without a connection.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`, `summary` at its summary and
/// `row` at the row of `uid`.
unsafe fn refile(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    row: *mut CamelMessageInfo,
    target: &Id,
) -> Result<Marked, StoreError> {
    let filed = |remove, failure| Ok(Marked::Filed { remove, failure });
    // SAFETY: the contract above.
    unsafe {
        let Some(mailbox) = mailbox_of(folder) else {
            return Ok(Marked::Plain);
        };
        let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
        let filing = Filing::moved_from_account(mailbox.clone(), owner.clone(), target.clone());
        // Read before the first request: the user can also delete the message there while a
        // request runs, and that deletion stays.
        let deleted = walk.deleted_there(folder, uid, target);
        let moved_out = walk.moved_out_there(folder, uid, target);
        match land_late_filings(walk, folder, summary, uid) {
            Ok(()) | Err(StoreError::Disconnected) => {}
            Err(problem) => return Err(problem),
        }
        // With no answer, the move waits as it does with no connection.
        let mut unanswered = None;
        if pending_filing(row).is_some_and(|waiting| arrived_here(folder, &waiting)) {
            // The message is not here on the server yet. That filing goes
            // first, without the mark, so that the server learns once.
            let mut replay = replay_filing(walk, folder, summary, uid, Mark::Hold);
            if let Some(sent) = replay.landed.take() {
                walk.landed.push((uid.to_owned(), sent));
            }
            let refused = (replay.failure.as_ref()).is_some_and(StoreError::refuses_retry);
            if refused || replay.remove {
                return filed(replay.remove, replay.failure);
            }
            unanswered = replay.failure;
            // A row that no folder shows would hide the message.
            if pending_filing(row).is_some() && walk.other(folder, target, owner.as_ref()).is_none()
            {
                return filed(false, unanswered);
            }
        } else {
            // A filing that only this row carries goes first, or the new one
            // writes over it.
            match send_waiting_first(walk, folder, summary, uid, &filing) {
                Err(StoreError::NoMessage(_)) => return filed(true, None),
                sent => sent?,
            }
        }

        let mark = match pending_filing(row) {
            Some(_) => Mark::Send,
            None => Mark::SendNew,
        };
        match queue_filing(folder, summary, uid, &filing, false, true)? {
            Filed::Queued(queued) => {
                let replay = match unanswered {
                    Some(problem) => Replay::failed(problem),
                    None => replay_filing(walk, folder, summary, uid, mark),
                };
                let waits = pending_filing(row).is_some();
                if waits && !walk.arrive(folder, summary, uid, &queued, true) {
                    take_deletion_off(row);
                }
                if waits && has_late_filing(row) {
                    // After the arrival, which ends a reverse mark in `target`.
                    join_other_filings(walk, folder, uid, target, Some(row));
                }
                if waits || replay.failure.is_none() {
                    if let Some(own) = &moved_out {
                        walk.keep_returned(folder, uid, target, own);
                    }
                    if deleted {
                        walk.undelete(folder, uid, target);
                    }
                }
                filed(replay.remove, replay.failure)
            }
            Filed::Rechained(joined) => {
                walk.arrive(folder, summary, uid, &joined, true);
                join_other_filings(walk, folder, uid, target, Some(row));
                if let Some(own) = &moved_out {
                    walk.keep_returned(folder, uid, target, own);
                }
                if deleted {
                    walk.undelete(folder, uid, target);
                }
                filed(true, unanswered)
            }
            _ => Ok(Marked::Plain),
        }
    }
}
