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
//! While a folder is open under its old path, the user can open the new path too.
//! The mailbox then has two sets of rows. Rows with no change that waits are only a
//! copy of the server, so they go if the other set has such a change
//! ([`drop_idle_copies`]).

use std::collections::BTreeSet;
use std::ffi::CStr;
use std::sync::{Arc, Mutex};

use eds_sys::compat::{
    store_db_delete_folder, store_db_folder_waits, store_db_folders, store_db_rename_folder,
};
use eds_sys::{
    CamelFolder, CamelStore, camel_folder_dup_full_name, camel_store_dup_opened_folders,
};
use glib_sys::{GTRUE, g_free, g_ptr_array_free};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::lock;
use jmap_mail_sync::FolderTree;
use jmap_proto::Id;

use crate::folder::JmapFolder;
use crate::folder_info::c_string;
use crate::store::JmapStore;
use crate::summary::read_header;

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
        let settled = unsafe { settle(store, &tree, &paths.opening) };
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

/// Moves the rows, and returns whether no open folder was in the way.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`.
unsafe fn settle(store: *mut CamelStore, tree: &FolderTree, opening: &[String]) -> bool {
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
        path.is_none_or(|path| path == rows.path)
    }) {
        return true;
    }

    // SAFETY: the contract above.
    let mut open = unsafe { open_paths(store) };
    open.extend(opening.iter().cloned());
    // SAFETY: the contract above.
    unsafe { drop_idle_copies(store, &mut stored, path_of, &open) };
    let (moves, blocked) = plan(&stored, path_of, &open);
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

/// Removes the rows at the path of a mailbox if none of them has a change that is
/// not on the server, and if other rows of the mailbox have one. Those rows can then
/// move to the path.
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
            let path = rows.mailbox.as_deref().and_then(&path_of);
            let others = stored.iter().filter(|other| {
                other.mailbox == rows.mailbox
                    && other.path != rows.path
                    && !open.contains(&other.path)
            });
            path.as_ref() == Some(&rows.path)
                && !open.contains(&rows.path)
                && others.into_iter().any(|other| waits(other) == Some(true))
                && waits(rows) == Some(false)
        })
        .map(|rows| rows.path.clone())
        .collect();
    for path in idle {
        // SAFETY: the contract above. No folder is open at the path.
        if unsafe { store_db_delete_folder(store, &c_string(&path)) } {
            tracing::info!(path, "the rows at the old path of a folder replace these");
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
    let wanted: BTreeSet<String> = moves
        .iter()
        .filter_map(|rows| match &rows.to {
            Goal::Path(to) => Some(to.clone()),
            Goal::Wait | Goal::Deleted => None,
        })
        .collect();
    moves.retain(|rows| rows.to != Goal::Deleted || wanted.contains(&rows.from));
    (moves, blocked)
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
                let name = camel_folder_dup_full_name(folder.as_ptr());
                let path = read_string(name);
                g_free(name.cast());
                Some((path?, folder))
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
        let (moves, blocked) = plan(&stored(rows), path_of, &open);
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
