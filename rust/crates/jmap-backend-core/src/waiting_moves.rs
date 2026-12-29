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
//! The notes are in a file beside the cache, because a second connection to the database
//! of another collection waits for a refresh that runs there.

use std::collections::BTreeMap;
use std::ffi::{CStr, OsStr};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use eds_sys::{ECache, e_cache_get_filename};
use serde::{Deserialize, Serialize};

use crate::origin;
use crate::poison::lock;
use crate::refused_uploads::pending;

const FILE: &str = "jmap-waiting-moves";
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// A change of a file holds this lock.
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
        update(cache, |notes| {
            let mut objects = notes
                .filter(|notes| {
                    notes.collection == collection && origin::same(&notes.origin, origin)
                })
                .map_or_else(BTreeMap::new, |notes| notes.objects);
            objects.insert(row.to_owned(), id.to_owned());
            Some(Notes {
                origin: origin.to_owned(),
                collection: collection.to_owned(),
                objects,
            })
        });
    }
}

/// Removes the note of each row that does not wait any more.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn prune(cache: *mut ECache) {
    // SAFETY: the contract of this function.
    unsafe { update(cache, |notes| notes) }
}

/// The other collection of `origin` that the object `id` waits to join.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn target_of(cache: *mut ECache, origin: &str, id: &str) -> Option<String> {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) }?;
    others(&path, origin)
        .find(|notes| notes.objects.values().any(|object| object == id))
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

/// The row in another collection of `origin` in which the object `id` waits.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn row_of(cache: *mut ECache, origin: &str, id: &str) -> Option<String> {
    // SAFETY: the contract of this function.
    let path = unsafe { path_of(cache) }?;
    others(&path, origin)
        .flat_map(|notes| notes.objects)
        .find_map(|(row, object)| (object == id).then_some(row))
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

/// The notes of the other collections. EDS has one directory for each cache, side by side.
fn others(path: &Path, origin: &str) -> impl Iterator<Item = Notes> {
    let own = path.parent().map(Path::to_owned);
    let all = own.as_deref().and_then(Path::parent);
    let dirs = all.and_then(|all| fs::read_dir(all).ok());
    dirs.into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(move |dir| Some(dir) != own.as_ref())
        .filter_map(|dir| read(&dir.join(FILE)))
        .filter(move |notes| origin::same(&notes.origin, origin))
}

fn read(path: &Path) -> Option<Notes> {
    let mut text = String::new();
    let file = fs::File::open(path).ok()?;
    file.take(MAX_BYTES).read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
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
    let _changes = lock(&CHANGES);
    let before = read(&path);
    let after = change(before.clone()).and_then(|mut notes| {
        // SAFETY: the contract of this function.
        notes
            .objects
            .retain(|row, _| unsafe { pending(cache, row) }.is_some());
        (!notes.objects.is_empty()).then_some(notes)
    });
    if after == before {
        return;
    }
    if let Err(error) = write(&path, after.as_ref()) {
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
