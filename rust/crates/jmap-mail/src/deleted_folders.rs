// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The messages that wait for their upload to a folder that is gone.
//!
//! A message that the user saves offline is only on this computer
//! ([`crate::append`]). If another client deletes its folder, no folder shows
//! the message and no walk uploads it. The refresh of the Inbox thus moves such
//! a message to the Inbox, and tells the user. The next synchronize uploads it
//! from there.
//!
//! Each row goes to the Inbox and to the disk before it leaves the old folder.
//! After a crash between the two, the Inbox has the uid already, and only the
//! old row goes. The bytes stay where they are, because the uid is their key.
//!
//! A new folder can have the path of the deleted one. Then the message goes to
//! that folder when it opens ([`crate::summary::adopt_origin`]).

use std::ptr;
use std::sync::Arc;

use eds_sys::{
    CAMEL_MESSAGE_DELETED, CamelFolder, CamelFolderSummary, CamelStore, camel_folder_changed,
    camel_folder_get_folder_summary, camel_folder_get_full_name, camel_folder_get_parent_store,
    camel_folder_summary_add, camel_folder_summary_check_uid, camel_folder_summary_get,
    camel_folder_summary_lock, camel_folder_summary_save, camel_folder_summary_unlock,
    camel_message_info_clone, camel_message_info_get_flags,
};
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error};
use jmap_backend_core::i18n::translate_with;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::lock;
use jmap_mail_sync::{Filing, FolderInfo, FolderRole};
use jmap_proto::Id;

use crate::changes::Changes;
use crate::failures::warn_user;
use crate::folder::{JmapFolder, has_role, new_folder, parent_store};
use crate::folder_info::c_string;
use crate::message_info::{
    PendingAppend, drop_pending_filing, is_synthetic_uid, pending_append, pending_filing,
    set_pending_append, set_pending_filing,
};
use crate::moved_folders::{mailbox_of_key, open_folders, stored_folders};
use crate::store::JmapStore;
use crate::summary::{mailbox_key, remove_settled_row, row_uids};

/// Moves each message that waits for its upload to a deleted folder into
/// `folder`, if `folder` is the Inbox of the account.
///
/// This reads the database one time for each new folder tree. It makes no
/// request.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary. The
/// folder must have settled on the connected server.
pub(crate) unsafe fn rescue_messages(folder: *mut CamelFolder, summary: *mut CamelFolderSummary) {
    // SAFETY: the contract above. The folder keeps its store alive.
    let (store, instance, inbox) = unsafe {
        if !has_role(folder, FolderRole::Inbox) {
            return;
        }
        let jmap_folder = JmapFolder::borrow(folder);
        let inbox = jmap_folder
            .filter(|folder| folder.owner().is_none())
            .and_then(JmapFolder::mailbox);
        let (Some(instance), Some(inbox)) = (parent_store(folder), inbox) else {
            return;
        };
        (camel_folder_get_parent_store(folder), instance, inbox)
    };
    let (Some(slot), Some(tree)) = (instance.row_paths(), instance.cached_tree()) else {
        return;
    };
    // The lock stops a move of the rows by `crate::moved_folders`.
    let mut paths = lock(slot);
    let done = paths.rescued.as_ref();
    if done.is_some_and(|done| Arc::ptr_eq(done, &tree)) {
        return;
    }
    let Some(origin) = tree.origin() else {
        return;
    };
    // SAFETY: a live store.
    let Some(stored) = (unsafe { stored_folders(store, origin) }) else {
        return;
    };
    // SAFETY: a live store.
    let mut open = unsafe { open_folders(store) };

    let mut all = true;
    let mut news = Vec::new();
    for rows in stored {
        let Some((id, owner)) = rows.mailbox.as_deref().and_then(mailbox_of_key) else {
            continue;
        };
        if tree.by_id_in_account(&id, owner.as_ref()).is_some() || tree.find(&rows.path).is_some() {
            continue;
        }
        if paths.opening.contains(&rows.path) {
            all = false;
            continue;
        }
        // SAFETY: a live store. No other folder object writes these rows: this
        // is the open one, or the lock above prevents that one opens.
        let rescued = unsafe {
            let is_shared = owner.is_some();
            let Some(old) = folder_of_rows(store, &mut open, &rows.path, id, owner) else {
                continue;
            };
            move_waiting(old.as_ptr(), is_shared, folder, summary, &inbox)
        };
        all &= rescued.complete;
        if rescued.is_news {
            news.push(rows.path);
        }
    }
    if all {
        paths.rescued = Some(tree);
    }
    drop(paths);
    for path in news {
        // SAFETY: the contract above.
        unsafe { announce(folder, &path) };
    }
}

/// Removes each message that waits for its upload to the folder `deleted`,
/// because the user deleted that folder.
///
/// Camel removes only the rows of an open folder. A message with a queued move
/// or copy stays for [`rescue_messages`].
///
/// # Safety
///
/// `store` must point at the live `CamelStore` that `instance` is.
pub(crate) unsafe fn forget_messages(
    store: *mut CamelStore,
    instance: &JmapStore,
    deleted: &FolderInfo,
) {
    let Some(origin) = instance.origin() else {
        return;
    };
    let FolderInfo {
        id,
        path,
        account_id: owner,
        ..
    } = deleted;
    // The lock stops a move of the rows by `crate::moved_folders`.
    let _paths = instance.row_paths().map(lock);
    // SAFETY: the contract above. `Owned` releases the reference of each row.
    unsafe {
        // The rows at the path can still be from an earlier folder.
        let key = mailbox_key(id, owner.as_ref());
        let stored = stored_folders(store, &origin).unwrap_or_default();
        if !stored
            .iter()
            .any(|rows| rows.path == *path && rows.mailbox.as_ref() == Some(&key))
        {
            return;
        }
        let mut open = open_folders(store);
        let old = folder_of_rows(store, &mut open, path, id.clone(), owner.clone());
        let Some(old) = old else {
            return;
        };
        let summary = camel_folder_get_folder_summary(old.as_ptr());
        let bytes = JmapFolder::borrow(old.as_ptr()).and_then(JmapFolder::pending_append_cache);
        let (Some(bytes), false) = (bytes, summary.is_null()) else {
            return;
        };
        for uid in row_uids(summary) {
            let key = c_string(&uid);
            let waits = is_synthetic_uid(&uid)
                && Owned::from_raw(camel_folder_summary_get(summary, key.as_ptr())).is_some_and(
                    |info| {
                        pending_append(info.as_ptr()).is_some()
                            && pending_filing(info.as_ptr()).is_none()
                    },
                );
            if waits && remove_settled_row(summary, &key) {
                bytes.remove(&uid);
            }
        }
    }
}

/// The folder object for the rows of a deleted folder: the open one in `open`,
/// or a new one that Camel does not know.
///
/// # Safety
///
/// `store` must point at a live `JmapStore`.
unsafe fn folder_of_rows(
    store: *mut CamelStore,
    open: &mut Vec<(String, Owned<CamelFolder>)>,
    path: &str,
    id: Id,
    account_id: Option<Id>,
) -> Option<Owned<CamelFolder>> {
    if let Some(index) = open.iter().position(|(open, _)| open == path) {
        return Some(open.swap_remove(index).1);
    }
    let gone = FolderInfo {
        id,
        path: path.to_owned(),
        display_name: path.to_owned(),
        role: None,
        total: 0,
        unread: 0,
        subscribed: false,
        may_add_items: None,
        may_remove_items: None,
        may_set_seen: None,
        may_set_keywords: None,
        may_share: None,
        account_id,
        children: Vec::new(),
    };
    // SAFETY: the contract above. The caller owns the new folder.
    unsafe { Owned::from_raw(new_folder(store, &gone)) }
}

/// What [`move_waiting`] did.
struct Rescued {
    /// Whether the user sees a new message in the Inbox.
    is_news: bool,
    /// Whether no message is left. If not, the next refresh tries again.
    complete: bool,
}

/// Moves the waiting messages of `old` into `folder`.
///
/// # Safety
///
/// `old` and `folder` must point at live `JmapFolder`s of one store, and
/// `summary` at the summary of `folder`.
unsafe fn move_waiting(
    old: *mut CamelFolder,
    is_shared: bool,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    inbox: &Id,
) -> Rescued {
    // SAFETY: the contract above. `Owned` releases the reference of each row.
    unsafe {
        let from = camel_folder_get_folder_summary(old);
        let bytes = JmapFolder::borrow(old).and_then(JmapFolder::pending_append_cache);
        let mut rescued = Rescued {
            is_news: false,
            complete: true,
        };
        let (Some(bytes), false) = (bytes, from.is_null()) else {
            return rescued;
        };
        let mut moved = Vec::new();
        let (mut arrived, mut left) = (Changes::new(), Changes::new());
        for uid in row_uids(from) {
            if !is_synthetic_uid(&uid) {
                continue;
            }
            let key = c_string(&uid);
            let Some(info) = Owned::from_raw(camel_folder_summary_get(from, key.as_ptr())) else {
                rescued.complete = false;
                continue;
            };
            if pending_append(info.as_ptr()).is_none() {
                continue;
            }
            if matches!(bytes.load(&uid), Ok(None)) {
                // The Inbox uploaded it, and then the old row did not go.
                tracing::warn!(uid, "a queued append of a deleted folder has no bytes");
                moved.push(uid);
                continue;
            }
            let copy = Owned::from_raw(camel_message_info_clone(info.as_ptr(), summary));
            let Some(copy) = copy else {
                rescued.complete = false;
                continue;
            };
            let append = PendingAppend::into_mailbox(inbox.clone());
            set_pending_append(copy.as_ptr(), Some(append));
            match pending_filing(copy.as_ptr()).map(|filing| from_inbox(&filing, is_shared, inbox))
            {
                Some(Some(filing)) => set_pending_filing(copy.as_ptr(), Some(filing)),
                Some(None) => {
                    drop_pending_filing(copy.as_ptr());
                }
                None => {}
            }
            camel_folder_summary_lock(summary);
            let is_new = camel_folder_summary_check_uid(summary, key.as_ptr()) == GFALSE;
            if is_new {
                camel_folder_summary_add(summary, copy.as_ptr(), GTRUE);
            }
            camel_folder_summary_unlock(summary);
            if is_new {
                arrived.add(&uid);
                let flags = camel_message_info_get_flags(copy.as_ptr());
                rescued.is_news |= flags & CAMEL_MESSAGE_DELETED == 0;
            }
            moved.push(uid);
        }
        if moved.is_empty() {
            return rescued;
        }

        let mut failure: *mut GError = ptr::null_mut();
        if camel_folder_summary_save(summary, &mut failure) == GFALSE {
            rescued.complete = false;
            tracing::warn!(
                error = %crate::cache::describe(failure),
                "could not save the messages of a deleted folder in the Inbox"
            );
        } else {
            for uid in moved {
                if remove_settled_row(from, &c_string(&uid)) {
                    left.remove(&uid);
                } else {
                    rescued.complete = false;
                }
            }
        }
        g_clear_error(&mut failure);
        for (place, changes) in [(folder, &mut arrived), (old, &mut left)] {
            if !changes.is_empty() {
                camel_folder_changed(place, changes.as_ptr());
            }
        }
        rescued
    }
}

/// The `filing` of a message that is now in the Inbox. `None` if the message
/// stays there.
///
/// Without an account, a filing out of a shared folder names a mailbox of the
/// other account. The message is now in the account of the user.
fn from_inbox(filing: &Filing, is_shared: bool, inbox: &Id) -> Option<Filing> {
    if is_shared {
        return None;
    }
    let into = filing.into_mailbox().clone();
    let mut next = match filing.out_of_mailbox() {
        Some(_) => Filing::moved(inbox.clone(), into),
        None => Filing::copied_from(inbox.clone(), into),
    };
    if let Some(account) = filing.other_account() {
        next = next.into_other_account(account.clone());
    }
    (!next.is_empty()).then_some(next)
}

/// Tells the user where the messages of the deleted folder at `path` are.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder` with a parent store.
unsafe fn announce(folder: *mut CamelFolder, path: &str) {
    // SAFETY: the contract above. `read_string` copies the name.
    unsafe {
        let inbox = read_string(camel_folder_get_full_name(folder)).unwrap_or_default();
        // The path of parked rows is not a name (see `crate::moved_folders`).
        let text = match path.starts_with('/') {
            true => translate_with(
                // TRANSLATORS: shown when another program deleted a mail folder. %1$s is the name of the Inbox.
                c"A folder is not on the server any more. The messages that you saved in it while offline are now in the folder “%1$s”.",
                &[&inbox],
            ),
            false => translate_with(
                // TRANSLATORS: shown when another program deleted a mail folder. %1$s is the name of the deleted folder, %2$s is the name of the Inbox.
                c"The folder “%1$s” is not on the server any more. The messages that you saved in it while offline are now in the folder “%2$s”.",
                &[path, &inbox],
            ),
        };
        warn_user(folder, &text);
    }
}
