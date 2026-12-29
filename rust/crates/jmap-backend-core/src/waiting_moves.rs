// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline moves between two collections of one account.
//!
//! A move is a new object in one collection and a deletion in the other one. Each has
//! its own cache, and the order of the two uploads is not certain. When the deletion goes
//! first, it must not destroy the object. Thus the new collection notes here which
//! objects wait to join it, and the deletion reads the notes of all collections. An object
//! that comes back before its deletion went to the server also waits.
//!
//! If the new collection still shows the object from before, the move is a change of that
//! row. Thus a collection also notes its changed and its deleted rows.
//!
//! After the new collection sent its half, another client can take the object out of it
//! again. The deletion that still waits must not destroy the object then. Thus the new
//! collection also notes the objects that joined it.
//!
//! The notes are in a file beside the cache, because a second connection to the database
//! of another collection waits for a refresh that runs there.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, OsStr};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use eds_sys::{
    E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT, E_OFFLINE_STATE_LOCALLY_CREATED,
    E_OFFLINE_STATE_LOCALLY_DELETED, ECache, e_cache_get_filename, e_cache_lock, e_cache_unlock,
};
use serde::{Deserialize, Serialize};

use crate::origin;
use crate::poison::lock;
use crate::refused_uploads::{Pending, offline_state, pending};

const FILE: &str = "jmap-waiting-moves";
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// A change of a file holds this lock. Lock the cache first, because a refresh has locked it
/// when it calls [`prune`].
static CHANGES: Mutex<()> = Mutex::new(());

/// The objects that wait to join one collection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Notes {
    /// The server and the account; see [`crate::origin`].
    origin: String,
    /// The JMAP id of the collection.
    collection: String,
    /// The JMAP id of each object, by the row that waits in the cache.
    objects: BTreeMap<String, String>,
    /// The JMAP ids of the objects whose deletion waits.
    #[serde(default)]
    deleted: BTreeSet<String>,
    /// The JMAP ids of the objects that moved here on the server. The deletion from the old
    /// collection can still wait.
    #[serde(default)]
    joined: BTreeSet<String>,
}

impl Notes {
    fn unless_empty(self) -> Option<Self> {
        let is_empty = self.objects.is_empty() && self.deleted.is_empty() && self.joined.is_empty();
        (!is_empty).then_some(self)
    }

    /// The rows in which the object `id` waits.
    fn rows_of(&self, id: &str) -> impl Iterator<Item = &String> {
        let rows = self.objects.iter();
        rows.filter_map(move |(row, object)| (object == id).then_some(row))
    }

    /// Whether `id` waits as a new row. A changed row has the id as its name.
    fn has_new_row_of(&self, id: &str) -> bool {
        self.rows_of(id).any(|row| row != id)
    }
}

/// Notes that the new row `row` of `cache` is the object `id` of another collection.
///
/// Does nothing if the row does not wait for its upload.
///
/// # Safety
///
/// `cache` must be a live `ECache`.
pub unsafe fn note(cache: *mut ECache, origin: &str, collection: &str, row: &str, id: &str) {
    // SAFETY: the contract of this function.
    unsafe {
        change(cache, origin, collection, |notes| {
            notes.objects.insert(row.to_owned(), id.to_owned());
        });
    }
}

/// Notes that the object `id` has a change in its row in `cache`.
///
/// Does nothing if the change does not wait for its upload, or if the row is a new object.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn note_change(cache: *mut ECache, origin: &str, collection: &str, id: &str) {
    // SAFETY: the contract of this function.
    unsafe {
        if pending(cache, id) == Some(Pending::Modified) {
            note(cache, origin, collection, id, id);
        }
    }
}

/// Notes which of the objects `ids` wait for their deletion from `cache`, and does [`prune`].
///
/// # Safety
///
/// As [`note`].
pub unsafe fn note_deletions(
    cache: *mut ECache,
    origin: &str,
    collection: &str,
    ids: impl IntoIterator<Item = String>,
) {
    // SAFETY: the contract of this function.
    unsafe { change(cache, origin, collection, |notes| notes.deleted.extend(ids)) }
}

/// Notes that the object `id` moved to this collection on the server.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn note_joined(cache: *mut ECache, origin: &str, collection: &str, id: &str) {
    // SAFETY: the contract of this function.
    unsafe {
        change(cache, origin, collection, |notes| {
            notes.joined.insert(id.to_owned());
        });
    }
}

/// Removes the note of [`note_joined`], because the user deleted the object here.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn forget_joined(cache: *mut ECache, id: &str) {
    // SAFETY: the contract of this function.
    unsafe {
        update(cache, |mut notes| {
            if let Some(notes) = &mut notes {
                notes.joined.remove(id);
            }
            notes
        });
    }
}

/// Removes the notes of [`note_joined`] in the other collections, because the deletion of the
/// object `id` from this one ended.
///
/// The notes stay while one more collection waits to delete the object.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn end_move(cache: *mut ECache, origin: &str, id: &str) {
    // SAFETY: the contract of this function.
    let Some(path) = (unsafe { path_of(cache) }) else {
        return;
    };
    let _changes = lock(&CHANGES);
    let others: Vec<_> = other_files(&path, origin).collect();
    if others.iter().any(|(_, notes)| notes.deleted.contains(id)) {
        return;
    }
    for (path, mut notes) in others {
        if notes.joined.remove(id) {
            replace(&path, notes.unless_empty().as_ref());
        }
    }
}

/// Whether the object `id` waits for its deletion.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn deletion_waits(cache: *mut ECache, id: &str) -> bool {
    // SAFETY: the contract of this function.
    let state = unsafe { offline_state(cache, id) };
    state == E_OFFLINE_STATE_LOCALLY_DELETED
}

/// Whether the object `id` waits to join this collection as a new row, which the next upload sends.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn joins_here(cache: *mut ECache, origin: &str, id: &str) -> bool {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) };
    let notes = path.and_then(|path| read(&path));
    notes.is_some_and(|notes| {
        let mut rows = notes.rows_of(id).filter(|row| *row != id);
        origin::same(&notes.origin, origin)
            // SAFETY: the contract of this function. The upload skips a refused row.
            && rows.any(|row| unsafe { offline_state(cache, row) } == E_OFFLINE_STATE_LOCALLY_CREATED)
    })
}

/// Whether the deletion of the object `id`, which waits here, is one half of a move, and the
/// other half is on the server already.
///
/// This does not lock the cache.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn is_half_of_move(cache: *mut ECache, origin: &str, id: &str) -> bool {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) };
    path.is_some_and(|path| {
        others(&path, origin).any(|notes| notes.joined.contains(id) && !notes.deleted.contains(id))
    })
}

/// Removes the note of each row that does not wait any more, and of each object that no
/// other collection waits to delete.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn prune(cache: *mut ECache) {
    // SAFETY: the contract of this function.
    unsafe {
        let path = path_of(cache);
        update(cache, |mut notes| {
            if let (Some(notes), Some(path)) = (&mut notes, &path)
                && !notes.joined.is_empty()
            {
                let others: Vec<_> = others(path, &notes.origin).collect();
                notes
                    .joined
                    .retain(|id| others.iter().any(|other| other.deleted.contains(id)));
            }
            notes
        });
    }
}

/// The other collection of `origin` that the object `id` waits to join.
///
/// A new row goes before a changed one, which can be an older edit.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn target_of(cache: *mut ECache, origin: &str, id: &str) -> Option<String> {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) }?;
    others(&path, origin)
        .filter(|notes| notes.rows_of(id).next().is_some())
        .max_by_key(|notes| notes.has_new_row_of(id))
        .map(|notes| notes.collection)
}

/// The object that waits as the row `row` in another collection of `origin`.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn object_of(cache: *mut ECache, origin: &str, row: &str) -> Option<String> {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) }?;
    others(&path, origin).find_map(|mut notes| notes.objects.remove(row))
}

/// The rows in the other collections of `origin` in which the object `id` waits.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn rows_of(cache: *mut ECache, origin: &str, id: &str) -> Vec<String> {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) };
    let notes = path.iter().flat_map(|path| others(path, origin));
    notes
        .flat_map(|notes| notes.rows_of(id).cloned().collect::<Vec<_>>())
        .collect()
}

/// Whether the object `id` waits for its deletion from another collection of `origin`, and
/// waits in no other one as a new row.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn moves_to_old_row(cache: *mut ECache, origin: &str, id: &str) -> bool {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) };
    let notes: Vec<_> = path.iter().flat_map(|path| others(path, origin)).collect();
    notes.iter().any(|notes| notes.deleted.contains(id))
        && !notes.iter().any(|notes| notes.has_new_row_of(id))
}

/// The file beside the database of `cache`. `None` for a database in memory.
///
/// # Safety
///
/// As [`note`].
unsafe fn path_of(cache: *mut ECache) -> Option<PathBuf> {
    // SAFETY: a live cache, which owns the string.
    let filename = unsafe {
        let filename = e_cache_get_filename(cache);
        if filename.is_null() {
            return None;
        }
        CStr::from_ptr(filename)
    };
    let dir = Path::new(OsStr::from_bytes(filename.to_bytes())).parent()?;
    (!dir.as_os_str().is_empty()).then(|| dir.join(FILE))
}

/// The notes of the other collections.
fn others(path: &Path, origin: &str) -> impl Iterator<Item = Notes> {
    other_files(path, origin).map(|(_, notes)| notes)
}

/// The files of the other collections. EDS has one directory for each cache, side by side.
fn other_files(path: &Path, origin: &str) -> impl Iterator<Item = (PathBuf, Notes)> {
    let own = path.parent().map(Path::to_owned);
    let all = own.as_deref().and_then(Path::parent);
    let dirs = all.and_then(|all| fs::read_dir(all).ok());
    dirs.into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(move |dir| Some(dir) != own.as_ref())
        .map(|dir| dir.join(FILE))
        .filter_map(|file| read(&file).map(|notes| (file, notes)))
        .filter(move |(_, notes)| origin::same(&notes.origin, origin))
}

fn read(path: &Path) -> Option<Notes> {
    let mut text = String::new();
    let file = fs::File::open(path).ok()?;
    file.take(MAX_BYTES).read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

/// As [`update`], for the notes of `collection`. Notes of a different one go.
///
/// # Safety
///
/// As [`note`].
unsafe fn change(
    cache: *mut ECache,
    origin: &str,
    collection: &str,
    change: impl FnOnce(&mut Notes),
) {
    // SAFETY: the contract of this function.
    unsafe {
        update(cache, |notes| {
            let same = notes.filter(|notes| {
                notes.collection == collection && origin::same(&notes.origin, origin)
            });
            let mut notes = same.unwrap_or_else(|| Notes {
                origin: origin.to_owned(),
                collection: collection.to_owned(),
                objects: BTreeMap::new(),
                deleted: BTreeSet::new(),
                joined: BTreeSet::new(),
            });
            change(&mut notes);
            Some(notes)
        });
    }
}

/// Changes the notes of `cache`, and keeps those of the rows that wait.
///
/// # Safety
///
/// As [`note`].
unsafe fn update(cache: *mut ECache, change: impl FnOnce(Option<Notes>) -> Option<Notes>) {
    // SAFETY: the contract of this function.
    let Some(path) = (unsafe { path_of(cache) }) else {
        return;
    };
    // SAFETY: a live cache. The lock is recursive, and this function always unlocks it.
    unsafe {
        e_cache_lock(cache, E_CACHE_LOCK_WRITE);
        let changes = lock(&CHANGES);
        let before = read(&path);
        let after = change(before.clone()).and_then(|mut notes| {
            notes.objects.retain(|row, _| pending(cache, row).is_some());
            let deleted = &mut notes.deleted;
            deleted.retain(|id| offline_state(cache, id) == E_OFFLINE_STATE_LOCALLY_DELETED);
            notes.unless_empty()
        });
        if after != before {
            replace(&path, after.as_ref());
        }
        drop(changes);
        e_cache_unlock(cache, E_CACHE_UNLOCK_COMMIT);
    }
}

/// [`write`], with a warning if it fails.
fn replace(path: &Path, notes: Option<&Notes>) {
    if let Err(error) = write(path, notes) {
        tracing::warn!(%error, "could not note the objects that move offline");
    }
}

/// Replaces the file in one step, or removes it.
fn write(path: &Path, notes: Option<&Notes>) -> io::Result<()> {
    let Some(notes) = notes else {
        return fs::remove_file(path);
    };
    let next = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&next)?;
    file.write_all(&serde_json::to_vec(notes)?)?;
    drop(file);
    fs::rename(&next, path)
}
