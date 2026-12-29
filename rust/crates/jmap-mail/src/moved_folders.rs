// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The stored rows of a mailbox whose path changed.
//!
//! Camel stores the rows of a folder under its path. A mailbox has an id, and
//! another client can change its path: a rename, a move, or a rename of a parent.
//! `camel_store_rename_folder_sync` moves the rows only for a rename in
//! Evolution, and only for an open folder. Without this module, the folder
//! opens with no rows, and each change that waits on an old row is lost. A new
//! folder with the old path would show the old rows.
//!
//! The header of each folder has the mailbox of its rows ([`crate::summary`]).
//! [`open_at`] compares the headers with the folder tree before a folder opens,
//! and moves the rows to the path that the mailbox has now.
//!
//! Two folders can exchange their names, so all rows that move first get a
//! path of their own, which starts with `/`. No folder has such a path. The
//! rows of a deleted mailbox stay there if another folder has its path. If the
//! process stops between the two steps, the next open completes the move.
//!
//! The rows of an open folder do not move, because the open folder writes to its
//! path. Rows that want the path of an open folder wait at a path of their own,
//! so that a new folder with their old path does not remove them. The next open
//! of a folder tries again.
//!
//! [`follow_names`] gives the open folders their new paths, when Camel gets the
//! folder list or a push tells of a change. Without it, a click on a name shows the
//! folder that had the name before.
//!
//! While a folder is open under its old path, the user can open the new path too.
//! The mailbox then has two sets of rows. Rows with no change that waits are only a
//! copy of the server, so they go if the other set has such a change
//! ([`drop_idle_copies`]).

use std::collections::BTreeSet;
use std::ffi::CStr;
use std::sync::{Arc, Mutex};

use eds_sys::compat::{
    store_db_delete_folder, store_db_folder_waits, store_db_folders, store_db_path_is_free,
    store_db_rename_folder,
};
use eds_sys::{
    CamelFolder, CamelStore, camel_folder_dup_full_name, camel_folder_get_folder_summary,
    camel_folder_rename, camel_folder_set_display_name, camel_folder_summary_lock,
    camel_folder_summary_unlock, camel_object_bag_abort, camel_object_bag_rekey,
    camel_object_bag_reserve, camel_store_dup_opened_folders, camel_store_get_folders_bag,
};
use glib_sys::{GTRUE, g_free, g_ptr_array_free};
use gobject_sys::g_object_unref;
use jmap_backend_core::marshal::{checked_borrow, read_string};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::lock;
use jmap_mail_sync::FolderTree;
use jmap_proto::Id;

use crate::folder::{JmapFolder, folder_type};
use crate::folder_info::c_string;
use crate::store::JmapStore;
use crate::summary::{mailbox_key, read_header};
use crate::transfer::FolderLock;

/// What a store knows about the paths of its rows.
#[derive(Default)]
pub(crate) struct RowPaths {
    /// The folder tree that the stored rows agree with.
    settled: Option<Arc<FolderTree>>,
    /// The folder tree whose deleted folders hold no message that waits for its
    /// upload.
    pub(crate) rescued: Option<Arc<FolderTree>>,
    /// The paths of the folders that open now. Camel does not list them yet.
    pub(crate) opening: Vec<String>,
}

/// A folder that opens, until the drop. Its rows stay at their path.
pub(crate) struct Opening<'a> {
    paths: &'a Mutex<RowPaths>,
    path: String,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut paths = lock(self.paths);
        if let Some(index) = paths.opening.iter().position(|path| *path == self.path) {
            paths.opening.swap_remove(index);
        }
    }
}

/// Moves the stored rows to the paths of the folder tree of `store`, and marks
/// the folder at `path` as one that opens. Call it before the rows load.
///
/// # Safety
///
/// `store` must point at the live `CamelStore` that `instance` is.
pub(crate) unsafe fn open_at<'a>(
    store: *mut CamelStore,
    instance: &'a JmapStore,
    path: &str,
) -> Option<Opening<'a>> {
    let slot = instance.row_paths()?;
    let mut paths = lock(slot);
    if let Some(tree) = instance.cached_tree()
        && !paths
            .settled
            .as_ref()
            .is_some_and(|settled| Arc::ptr_eq(settled, &tree))
    {
        // SAFETY: the contract above.
        let settled = unsafe { settle(store, &tree, &paths.opening, BTreeSet::new()) };
        paths.settled = settled.then_some(tree);
    }
    paths.opening.push(path.to_owned());
    Some(Opening {
        paths: slot,
        path: path.to_owned(),
    })
}

/// The rows of one folder in the database.
pub(crate) struct Stored {
    /// The path that Camel stores them under.
    pub(crate) path: String,
    /// The mailbox that they are from, if it is one of the connected account.
    pub(crate) mailbox: Option<String>,
}

/// The folders that have rows in the database of `store`. `None` if the read failed.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`.
pub(crate) unsafe fn stored_folders(store: *mut CamelStore, origin: &str) -> Option<Vec<Stored>> {
    let mut stored = Vec::new();
    let mut read = |path: &CStr, bdata: &CStr| {
        // SAFETY: a NUL-terminated string that lives for the call.
        let header = unsafe { read_header(bdata.as_ptr()) };
        stored.push(Stored {
            path: path.to_string_lossy().into_owned(),
            // The id names a different mailbox on a different server.
            mailbox: header
                .filter(|header| {
                    (header.origin.as_deref())
                        .is_some_and(|known| crate::origin::same(known, origin))
                })
                .and_then(|header| header.mailbox),
        });
    };
    // SAFETY: the contract above. `read` does not use the database.
    if !unsafe { store_db_folders(store, &mut read) } {
        tracing::warn!("could not read the folders of the cache");
        return None;
    }
    Some(stored)
}

/// The id and the owner of the mailbox that a header names.
pub(crate) fn mailbox_of_key(key: &str) -> Option<(Id, Option<Id>)> {
    let (owner, id) = key.split_once('/')?;
    Some((Id::from(id), (!owner.is_empty()).then(|| Id::from(owner))))
}

/// One move of rows.
#[derive(Debug, PartialEq, Eq)]
struct Move {
    from: String,
    mailbox: String,
    to: Goal,
}

#[derive(Debug, PartialEq, Eq)]
enum Goal {
    Path(String),
    /// An open folder has the path. The rows wait until it closes.
    Wait,
    /// The mailbox is deleted. The rows move only if other rows want their path.
    Deleted,
}

/// Moves the rows, and returns whether no open folder was in the way. The rows of a
/// deleted mailbox leave the paths in `wanted`.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`.
unsafe fn settle(
    store: *mut CamelStore,
    tree: &FolderTree,
    opening: &[String],
    wanted: BTreeSet<String>,
) -> bool {
    let Some(origin) = tree.origin() else {
        return true;
    };
    // SAFETY: the contract above.
    let Some(mut stored) = (unsafe { stored_folders(store, origin) }) else {
        return false;
    };
    let path_of = |mailbox: &str| {
        let (id, owner) = mailbox_of_key(mailbox)?;
        Some(tree.by_id_in_account(&id, owner.as_ref())?.path.clone())
    };
    if stored.iter().all(|rows| {
        let path = rows.mailbox.as_deref().and_then(path_of);
        path.map_or(!wanted.contains(&rows.path), |path| path == rows.path)
    }) {
        return true;
    }

    // SAFETY: the contract above.
    let mut open = unsafe { open_paths(store) };
    open.extend(opening.iter().cloned());
    // SAFETY: the contract above.
    unsafe { drop_idle_copies(store, &mut stored, path_of, &open) };
    let (moves, blocked) = plan(&stored, path_of, &open, wanted);
    // SAFETY: the contract above. No open folder has one of the paths.
    let rename = |from: &str, to: &str| unsafe {
        let moved = store_db_rename_folder(store, &c_string(from), &c_string(to));
        if !moved {
            tracing::warn!(from, to, "could not move the rows of a folder in the cache");
        }
        moved
    };
    let parked: Vec<_> = moves
        .iter()
        .filter(|rows| {
            let place = parking_place(&rows.mailbox);
            rows.from == place || rename(&rows.from, &place)
        })
        .collect();
    for rows in parked {
        if let Goal::Path(to) = &rows.to {
            tracing::info!(
                from = rows.from,
                to,
                "a folder has a new path, its rows move"
            );
            rename(&parking_place(&rows.mailbox), to);
        }
    }
    !blocked
}

/// Removes the rows of a mailbox if none of them has a change that is not on the
/// server, and if other rows of the mailbox have one or belong to an open folder.
/// Those rows can then have the path of the mailbox.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`, and `open` must have the paths of its
/// open folders.
unsafe fn drop_idle_copies(
    store: *mut CamelStore,
    stored: &mut Vec<Stored>,
    path_of: impl Fn(&str) -> Option<String>,
    open: &BTreeSet<String>,
) {
    // SAFETY: the contract above. Each path is from a header.
    let waits = |rows: &Stored| unsafe { store_db_folder_waits(store, &c_string(&rows.path)) };
    let idle: Vec<String> = stored
        .iter()
        .filter(|rows| {
            let is_listed = rows.mailbox.as_deref().and_then(&path_of).is_some();
            let mut others = (stored.iter())
                .filter(|other| other.mailbox == rows.mailbox && other.path != rows.path);
            is_listed
                && !open.contains(&rows.path)
                // An open folder has its rows in memory, so it does not need these.
                && others.any(|other| open.contains(&other.path) || waits(other) == Some(true))
                && waits(rows) == Some(false)
        })
        .map(|rows| rows.path.clone())
        .collect();
    for path in idle {
        // SAFETY: the contract above. No folder is open at the path.
        if unsafe { store_db_delete_folder(store, &c_string(&path)) } {
            tracing::info!(path, "other rows of the folder replace these");
            stored.retain(|rows| rows.path != path);
        }
    }
}

/// The path of rows that wait for their new path. It starts with `/`.
fn parking_place(mailbox: &str) -> String {
    format!("/{mailbox}")
}

/// The moves that put the rows at the paths that `path_of` gives, and whether
/// an open folder prevents one.
fn plan(
    stored: &[Stored],
    path_of: impl Fn(&str) -> Option<String>,
    open: &BTreeSet<String>,
    mut wanted: BTreeSet<String>,
) -> (Vec<Move>, bool) {
    let mut blocked = false;
    let mut moves: Vec<Move> = Vec::new();
    for rows in stored {
        let Some(mailbox) = rows.mailbox.clone() else {
            continue;
        };
        let to = path_of(&mailbox);
        if to.as_ref() == Some(&rows.path) {
            continue;
        }
        if open.contains(&rows.path) {
            blocked = true;
            continue;
        }
        let to = match to {
            None => Goal::Deleted,
            Some(to) if open.contains(&to) => {
                blocked = true;
                Goal::Wait
            }
            Some(to) => Goal::Path(to),
        };
        // Two sets of rows for one mailbox: only one can have the path.
        if to == Goal::Deleted || moves.iter().all(|other| other.mailbox != mailbox) {
            moves.push(Move {
                from: rows.path.clone(),
                mailbox,
                to,
            });
        }
    }
    // Rows that stay keep their path. Then the rows that want it stay too.
    loop {
        let before = moves.len();
        let from: BTreeSet<String> = moves.iter().map(|rows| rows.from.clone()).collect();
        let stays = |path: &String| {
            stored
                .iter()
                .any(|rows| rows.path == *path && !from.contains(&rows.path))
        };
        moves.retain(|rows| !matches!(&rows.to, Goal::Path(to) if stays(to)));
        if moves.len() == before {
            break;
        }
    }
    // The rows of a deleted mailbox move only out of the way.
    wanted.extend(moves.iter().filter_map(|rows| match &rows.to {
        Goal::Path(to) => Some(to.clone()),
        Goal::Wait | Goal::Deleted => None,
    }));
    moves.retain(|rows| rows.to != Goal::Deleted || wanted.contains(&rows.from));
    (moves, blocked)
}

/// The number of paths that [`follow_names`] tries for a folder that must wait.
const WAITING_PLACES: usize = 16;

/// An open folder whose mailbox has a different path now.
struct Misplaced {
    folder: Owned<CamelFolder>,
    from: String,
    /// The new path. `None` if the mailbox is deleted.
    to: Option<String>,
    display_name: Option<String>,
    /// The start of the paths where it waits while another folder holds `to`.
    aside: String,
    /// Whether `from` is now the path of another mailbox.
    blocks: bool,
}

/// Gives each open folder of `store` the path that its mailbox has in the held
/// folder tree, as `camel_store_rename_folder_sync` does for a rename in Evolution.
///
/// A folder keeps its old path if other rows or another folder object hold the new
/// one. If another mailbox has the old path now, the folder waits at a path of its own.
///
/// This waits for a refresh of a folder that moves. Call it with no folder locked, and
/// not while a folder opens on this thread.
///
/// It locks one folder at a time: a rename in Evolution locks many, in an order of its
/// own. After each wait it reads the tree again, because an older one has old names.
///
/// # Safety
///
/// `store` must point at the live `CamelStore` that `instance` is.
pub(crate) unsafe fn follow_names(store: *mut CamelStore, instance: &JmapStore) {
    let Some(slot) = instance.row_paths() else {
        return;
    };
    let mut settled: Option<Arc<FolderTree>> = None;
    // Folders that did not get their path. They keep the old one.
    let mut stuck: Vec<Owned<CamelFolder>> = Vec::new();
    while let Some(tree) = instance.cached_tree() {
        // SAFETY: the contract above.
        let (mut moving, taken) = unsafe { misplaced(store, &tree) };
        moving.retain(|next| {
            let same = |other: &Owned<CamelFolder>| other.as_ptr() == next.folder.as_ptr();
            !stuck.iter().any(same)
        });
        if moving.is_empty() {
            return;
        }
        if !(settled.as_ref()).is_some_and(|settled| Arc::ptr_eq(settled, &tree)) {
            for next in &moving {
                // Wait for each refresh now, so that no folder waits long at a path of
                // its own.
                // SAFETY: `next` holds the folder.
                drop(unsafe { FolderLock::acquire(next.folder.as_ptr()) });
            }
            let wanted = moving.iter().filter_map(|next| next.to.clone()).collect();
            // SAFETY: the contract above.
            unsafe { settle(store, &tree, &lock(slot).opening, wanted) };
            settled = Some(tree);
            continue;
        }

        let free = moving
            .iter()
            .position(|next| next.to.as_ref().is_some_and(|to| !taken.contains(to)));
        // Names can go round, or a second folder object can hold the path.
        let Some(index) = free.or_else(|| moving.iter().position(|next| next.blocks)) else {
            return;
        };
        let next = moving.swap_remove(index);
        // SAFETY: `next` holds the folder and lives longer than the lock.
        let _lock = unsafe { FolderLock::acquire(next.folder.as_ptr()) };
        // SAFETY: a live folder.
        let is_there = unsafe { full_name(next.folder.as_ptr()) }.as_ref() == Some(&next.from);
        let is_newest = (instance.cached_tree()).is_some_and(|now| Arc::ptr_eq(&now, &tree));
        if !is_there || !is_newest {
            continue;
        }
        // SAFETY: the contract above. This thread has the lock of the folder.
        let rename = |to: &String| unsafe { rename_open(store, slot, &next, to) };
        let moved = match (free, &next.to) {
            (Some(_), Some(to)) => rename(to),
            // Rows of an earlier copy of the folder can wait at the first places.
            _ => (0..WAITING_PLACES).any(|place| rename(&format!("{}/{place}", next.aside))),
        };
        if !moved {
            tracing::debug!(from = next.from, "an open folder keeps its old path");
            stuck.push(next.folder);
        }
    }
}

/// The open folders whose mailbox has a different path in `tree`, and the paths of
/// all open folders. A deleted mailbox counts if its path belongs to another one.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`.
unsafe fn misplaced(
    store: *mut CamelStore,
    tree: &FolderTree,
) -> (Vec<Misplaced>, BTreeSet<String>) {
    let mut taken = BTreeSet::new();
    let mut found = Vec::new();
    // SAFETY: the contract above.
    for (from, folder) in unsafe { open_folders(store) } {
        taken.insert(from.clone());
        // SAFETY: `Owned` holds the folder, and the borrow checks its type.
        let Some(instance) =
            (unsafe { checked_borrow::<_, JmapFolder>(folder.as_ptr(), folder_type()) })
        else {
            continue;
        };
        // The id names a different mailbox on a different server.
        let ours = (instance.origin().as_deref().zip(tree.origin()))
            .is_some_and(|(known, origin)| crate::origin::same(known, origin));
        let Some(mailbox) = instance.mailbox().filter(|_| ours) else {
            continue;
        };
        let owner = instance.owner();
        let aside = parking_place(&mailbox_key(&mailbox, owner.as_ref()));
        let blocks = tree.find(&from).is_some();
        let (to, display_name) = match tree.by_id_in_account(&mailbox, owner.as_ref()) {
            Some(listed) => (Some(listed.path.clone()), Some(listed.display_name.clone())),
            None if blocks => (None, None),
            None => continue,
        };
        if to.as_ref() != Some(&from) {
            found.push(Misplaced {
                folder,
                from,
                to,
                display_name,
                aside,
                blocks,
            });
        }
    }
    (found, taken)
}

/// Gives an open folder the path `to`, in the bag of the store, in the folder and in
/// the database. Returns whether the path was free.
///
/// # Safety
///
/// `store` must point at the live store of the folder. This thread must have the lock
/// of the folder, and must not hold `slot` or reserve a path.
unsafe fn rename_open(
    store: *mut CamelStore,
    slot: &Mutex<RowPaths>,
    moving: &Misplaced,
    to: &str,
) -> bool {
    let path = c_string(to);
    let folder = moving.folder.as_ptr();
    // SAFETY: the contract above. The bag belongs to the live store, and the strings
    // live for the calls. The reservation keeps the path free until the abort: a
    // second folder with the key of a first one breaks the bag. The summary lock
    // stops a save of Camel's timer, which reads the path and then writes the rows.
    unsafe {
        let bag = camel_store_get_folders_bag(store);
        let holder = camel_object_bag_reserve(bag, path.as_ptr().cast());
        if !holder.is_null() {
            g_object_unref(holder.cast());
            return false;
        }
        let paths = lock(slot);
        let summary = camel_folder_get_folder_summary(folder);
        camel_folder_summary_lock(summary);
        let free = store_db_path_is_free(store, &path);
        if free {
            tracing::info!(from = moving.from, to, "an open folder has a new path");
            camel_object_bag_rekey(bag, folder.cast(), path.as_ptr().cast());
            camel_folder_rename(folder, path.as_ptr());
            if let Some(name) = moving
                .display_name
                .as_deref()
                .filter(|_| moving.to.as_deref() == Some(to))
            {
                camel_folder_set_display_name(folder, c_string(name).as_ptr());
            }
        }
        camel_folder_summary_unlock(summary);
        drop(paths);
        camel_object_bag_abort(bag, path.as_ptr().cast());
        free
    }
}

/// The paths of the open folders of `store`.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`.
unsafe fn open_paths(store: *mut CamelStore) -> BTreeSet<String> {
    // SAFETY: the contract above.
    let folders = unsafe { open_folders(store) };
    folders.into_iter().map(|(path, _)| path).collect()
}

/// A copy of the path of `folder`. Another thread can change the path.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn full_name(folder: *mut CamelFolder) -> Option<String> {
    // SAFETY: the contract above. The caller owns the string.
    unsafe {
        let name = camel_folder_dup_full_name(folder);
        let path = read_string(name);
        g_free(name.cast());
        path
    }
}

/// The open folders of `store`, with their paths.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`.
pub(crate) unsafe fn open_folders(store: *mut CamelStore) -> Vec<(String, Owned<CamelFolder>)> {
    // SAFETY: the contract above. The caller owns the array and a reference to
    // each folder in it. `Owned` releases the reference.
    unsafe {
        let folders = camel_store_dup_opened_folders(store);
        if folders.is_null() {
            return Vec::new();
        }
        let open = (0..(*folders).len as usize)
            .filter_map(|index| {
                let folder = (*folders).pdata.add(index).read().cast::<CamelFolder>();
                let folder = Owned::from_raw(folder)?;
                Some((full_name(folder.as_ptr())?, folder))
            })
            .collect();
        g_ptr_array_free(folders, GTRUE);
        open
    }
}

/// The folders of `store` that are open for a mailbox. After a rename by another
/// client, an open folder still has its old path.
pub(crate) fn take_open(
    open: &mut Vec<(String, Owned<CamelFolder>)>,
    mailbox: &Id,
    owner: Option<&Id>,
) -> Vec<(String, Owned<CamelFolder>)> {
    open.extract_if(.., |(_, folder)| {
        // SAFETY: `Owned` holds a reference to the folder, and `borrow` checks its type.
        unsafe { JmapFolder::borrow(folder.as_ptr()) }.is_some_and(|folder| {
            folder.mailbox().as_ref() == Some(mailbox) && folder.owner().as_ref() == owner
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(rows: &[(&str, &str)]) -> Vec<Stored> {
        rows.iter()
            .map(|(path, mailbox)| Stored {
                path: (*path).to_owned(),
                mailbox: (!mailbox.is_empty()).then(|| (*mailbox).to_owned()),
            })
            .collect()
    }

    /// The moves of `rows` in a tree with the given mailboxes, as text.
    fn planned(rows: &[(&str, &str)], tree: &[(&str, &str)], open: &[&str]) -> (Vec<String>, bool) {
        let path_of = |mailbox: &str| {
            tree.iter()
                .find(|(_, id)| *id == mailbox)
                .map(|(path, _)| (*path).to_owned())
        };
        let open = open.iter().map(|path| (*path).to_owned()).collect();
        let (moves, blocked) = plan(&stored(rows), path_of, &open, BTreeSet::new());
        let moves = moves
            .into_iter()
            .map(|rows| match rows.to {
                Goal::Path(to) => format!("{} > {to}", rows.from),
                Goal::Wait => format!("{} waits", rows.from),
                Goal::Deleted => format!("{} > -", rows.from),
            })
            .collect();
        (moves, blocked)
    }

    #[test]
    fn rows_that_are_in_place_do_not_move() {
        let tree = [("Work", "/1"), ("Work", "bob/1")];
        assert_eq!(planned(&[("Work", "/1")], &tree, &[]), (vec![], false));
    }

    #[test]
    fn two_folders_can_exchange_their_names() {
        assert_eq!(
            planned(
                &[("A", "/1"), ("B", "/2")],
                &[("B", "/1"), ("A", "/2")],
                &[]
            ),
            (vec!["A > B".to_owned(), "B > A".to_owned()], false)
        );
    }

    #[test]
    fn the_rows_of_a_deleted_mailbox_move_only_out_of_the_way() {
        let tree = [("Work", "/2")];
        assert_eq!(planned(&[("Work", "/1")], &tree, &[]), (vec![], false));
        assert_eq!(
            planned(&[("Work", "/1"), ("Plans", "/2")], &tree, &[]),
            (
                vec!["Work > -".to_owned(), "Plans > Work".to_owned()],
                false
            )
        );
    }

    #[test]
    fn an_open_folder_keeps_its_rows_and_its_path() {
        let rows = [("A", "/1"), ("B", "/2")];
        let tree = [("B", "/1"), ("C", "/2")];
        assert_eq!(
            planned(&rows, &tree, &["B"]),
            (vec!["A waits".to_owned()], true)
        );
    }

    /// A new folder can then have the old path. The rows do not get in its way.
    #[test]
    fn rows_wait_for_the_path_of_an_open_folder() {
        let rows = [("A", "/1"), ("B", "/2")];
        let tree = [("B", "/1"), ("C", "/2")];
        assert_eq!(
            planned(&rows, &tree, &["C"]),
            (vec!["A > B".to_owned(), "B waits".to_owned()], true)
        );
    }

    #[test]
    fn rows_of_an_unknown_mailbox_stay() {
        let tree = [("Work", "/2")];
        assert_eq!(
            planned(&[("Work", ""), ("Plans", "/2")], &tree, &[]),
            (vec![], false)
        );
    }

    #[test]
    fn one_mailbox_gets_one_set_of_rows() {
        assert_eq!(
            planned(&[("A", "/1"), ("B", "/1")], &[("B", "/1")], &[]),
            (vec![], false)
        );
        assert_eq!(
            planned(&[("A", "/1"), ("B", "/1")], &[("C", "/1")], &[]),
            (vec!["A > C".to_owned()], false)
        );
    }

    #[test]
    fn a_move_that_stopped_in_the_middle_completes() {
        assert_eq!(
            planned(&[("/bob/1", "bob/1")], &[("Work", "bob/1")], &[]),
            (vec!["/bob/1 > Work".to_owned()], false)
        );
    }
}
