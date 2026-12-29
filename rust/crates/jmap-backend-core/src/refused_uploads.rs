// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline saves that the server refused, and that wait for the next upload.
//!
//! EDS stops the upload of the offline changes at an error that it does not
//! know, and then asks for no changes. Thus a backend reports a refused save
//! as done, and notes it here. At the end of the upload, EDS marks each row of
//! the cache as synchronised. [`mark_pending_again`] corrects the noted rows,
//! so that the next upload tries them again.
//!
//! The notes are in a key of the cache, so they survive a crash.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::{iter, ptr};

use eds_sys::{
    E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT, E_OFFLINE_STATE_LOCALLY_CREATED,
    E_OFFLINE_STATE_LOCALLY_DELETED, E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED,
    ECache, ECacheOfflineChange, EOfflineState, e_cache_dup_key, e_cache_get_offline_changes,
    e_cache_get_offline_state, e_cache_lock, e_cache_offline_change_free, e_cache_set_key,
    e_cache_set_offline_state, e_cache_unlock,
};
use glib_sys::{GFALSE, g_slist_free_full};
use serde::{Deserialize, Serialize};

use crate::error::cstring_lossy;
use crate::marshal::{read_string, take_string};

const KEY: &std::ffi::CStr = c"jmap-refused-uploads";

/// What a row of the cache waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Pending {
    /// The server does not have the object.
    Created,
    /// The server has an earlier version of the object.
    Modified,
}

/// Why a later try of a save gets the same answer.
#[derive(Debug, PartialEq, Eq)]
pub enum RefusedSave {
    /// The server does not have the object any more.
    Deleted,
    /// Any other cause, as text for the user.
    Because(String),
}

impl Pending {
    fn offline_state(self) -> EOfflineState {
        match self {
            Self::Created => E_OFFLINE_STATE_LOCALLY_CREATED,
            Self::Modified => E_OFFLINE_STATE_LOCALLY_MODIFIED,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Refused {
    uid: String,
    pending: Pending,
    reason: String,
    /// Whether EDS can have marked the row as synchronised since the refusal.
    parked: bool,
}

thread_local! {
    static CLIENT_SAVES: Cell<u32> = const { Cell::new(0) };
    static SAVED: RefCell<Saved> = const { RefCell::new(Saved::new()) };
}

/// What the saves of a client did.
#[derive(Debug, PartialEq, Eq)]
pub struct Saved {
    /// The uid of each object that the server has.
    pub uids: Vec<String>,
    /// The rows that EDS removes because the saved object has a different uid.
    ///
    /// Such a row can be of a different object that a refresh stored during the save.
    /// These are only the rows that have the form of a JMAP id.
    pub removed_rows: Vec<String>,
}

impl Saved {
    const fn new() -> Self {
        Self {
            uids: Vec::new(),
            removed_rows: Vec::new(),
        }
    }
}

/// Marks the saves of this thread as saves of a client until the drop.
///
/// A client gets the error of a refused save. An upload has no client.
#[must_use]
pub struct ClientSave(());

impl ClientSave {
    pub fn start() -> Self {
        CLIENT_SAVES.set(CLIENT_SAVES.get() + 1);
        Self(())
    }

    /// Notes that the server has the save of the row `row` as `uid`. Does nothing outside of
    /// a client save.
    pub fn saved(uid: String, row: Option<&str>) {
        if Self::runs() {
            SAVED.with_borrow_mut(|saved| {
                if let Some(row) = row
                    && row != uid
                    && jmap_object_sync::is_id(row)
                {
                    saved.removed_rows.push(row.to_owned());
                }
                if !saved.uids.contains(&uid) {
                    saved.uids.push(uid);
                }
            });
        }
    }

    /// Ends the save, and returns what it did.
    pub fn finish(self) -> Saved {
        SAVED.replace(Saved::new())
    }

    /// Whether this thread runs a save of a client.
    pub fn runs() -> bool {
        CLIENT_SAVES.get() > 0
    }
}

impl Drop for ClientSave {
    fn drop(&mut self) {
        CLIENT_SAVES.set(CLIENT_SAVES.get() - 1);
        SAVED.set(Saved::new());
    }
}

/// What the row `uid` waits for, or `None` if it has no offline save.
///
/// # Safety
///
/// `cache` must be a live `ECache`.
pub unsafe fn pending(cache: *mut ECache, uid: &str) -> Option<Pending> {
    // SAFETY: the contract of this function.
    let (state, notes) = unsafe { (offline_state(cache, uid), read(cache)) };
    let parked = notes
        .iter()
        .find(|note| note.parked && note.uid == uid)
        .map(|note| note.pending);
    match state {
        E_OFFLINE_STATE_LOCALLY_CREATED => Some(Pending::Created),
        // An offline edit of a parked row makes the row "modified", also if the server never had it.
        E_OFFLINE_STATE_LOCALLY_MODIFIED => parked.or(Some(Pending::Modified)),
        E_OFFLINE_STATE_SYNCED => parked,
        _ => None,
    }
}

/// The rows with an offline change that no upload sent to the server yet.
///
/// A refresh must not replace them with the server copy. The upload brings both
/// versions together. A refused row is not one of them.
///
/// # Safety
///
/// As [`pending`].
pub unsafe fn not_sent(cache: *mut ECache) -> HashSet<String> {
    // SAFETY: the contract of this function.
    let mut uids: HashSet<String> = unsafe { offline_changes(cache, |_| true) };
    if !uids.is_empty() {
        // SAFETY: the contract of this function.
        for note in unsafe { read(cache) } {
            uids.remove(&note.uid);
        }
    }
    uids
}

/// The rows that the user deleted offline, and whose deletion did not go to the server yet.
///
/// # Safety
///
/// As [`pending`].
pub unsafe fn deletions<C: FromIterator<String>>(cache: *mut ECache) -> C {
    // SAFETY: the contract of this function.
    unsafe { offline_changes(cache, |state| state == E_OFFLINE_STATE_LOCALLY_DELETED) }
}

/// The rows that the server has and whose offline change did not go to the server yet.
///
/// # Safety
///
/// As [`pending`].
pub unsafe fn edits<C: FromIterator<String>>(cache: *mut ECache) -> C {
    // SAFETY: the contract of this function.
    unsafe { offline_changes(cache, |state| state == E_OFFLINE_STATE_LOCALLY_MODIFIED) }
}

/// The rows with an offline change to a state that `wanted` takes.
///
/// # Safety
///
/// As [`pending`].
unsafe fn offline_changes<C: FromIterator<String>>(
    cache: *mut ECache,
    wanted: impl Fn(EOfflineState) -> bool,
) -> C {
    // SAFETY: a live cache. The call gives an owned list of valid changes with valid strings.
    unsafe {
        let changes = e_cache_get_offline_changes(cache, ptr::null_mut(), ptr::null_mut());
        let uids = iter::successors(changes.as_ref(), |link| link.next.as_ref())
            .map(|link| &*link.data.cast::<ECacheOfflineChange>())
            .filter(|change| wanted(change.state))
            .filter_map(|change| read_string(change.uid))
            .collect();
        g_slist_free_full(changes, Some(e_cache_offline_change_free));
        uids
    }
}

/// Notes that the server refused the offline save of `uid`.
///
/// Returns whether to tell the user `reason`: not if the user knows it, and not
/// if the row no longer waits, because another save or a refresh was faster.
/// Returns `None` if the cache did not take the note. Then the caller must
/// report the refused save as failed.
///
/// # Safety
///
/// As [`pending`].
pub unsafe fn note(cache: *mut ECache, uid: &str, pending: Pending, reason: &str) -> Option<bool> {
    let change = |notes: &mut Vec<Refused>| {
        let earlier = notes.iter().position(|note| note.uid == uid);
        // SAFETY: the contract of this function.
        let waits = match unsafe { offline_state(cache, uid) } {
            E_OFFLINE_STATE_LOCALLY_CREATED | E_OFFLINE_STATE_LOCALLY_MODIFIED => true,
            E_OFFLINE_STATE_SYNCED => earlier.is_some_and(|index| notes[index].parked),
            _ => false,
        };
        if !waits {
            return false;
        }
        let known = earlier.is_some_and(|index| notes.remove(index).reason == reason);
        notes.push(Refused {
            uid: uid.to_owned(),
            pending,
            reason: reason.to_owned(),
            parked: true,
        });
        !known
    };
    // SAFETY: the contract of this function.
    unsafe { update(cache, change) }
}

/// Removes the note of `uid`, because the server took the object or gave its own copy.
///
/// # Safety
///
/// As [`pending`].
pub unsafe fn forget(cache: *mut ECache, uid: &str) {
    // SAFETY: the contract of this function.
    let stored = unsafe { update(cache, |notes| notes.retain(|note| note.uid != uid)) };
    if stored.is_none() {
        tracing::warn!(uid, "could not remove the note of a refused upload");
    }
}

/// Gives each parked row its offline state back, and removes the notes of rows that wait no more.
///
/// `other_rows` gives the rows that EDS uploads together with a noted row, such as
/// the changed occurrences of a series. They get the same state.
///
/// Call this at the start of `get_changes_sync`, before EDS compares the cache
/// with the server.
///
/// # Safety
///
/// As [`pending`].
pub unsafe fn mark_pending_again(cache: *mut ECache, other_rows: impl Fn(&str) -> Vec<String>) {
    let mark = |note: &mut Refused| {
        // SAFETY: the contract of this function.
        let state = unsafe { offline_state(cache, &note.uid) };
        let waits = matches!(
            state,
            E_OFFLINE_STATE_LOCALLY_CREATED | E_OFFLINE_STATE_LOCALLY_MODIFIED
        );
        if !note.parked {
            return waits;
        }
        if !waits && state != E_OFFLINE_STATE_SYNCED {
            return false;
        }
        let mut marked = true;
        for row in other_rows(&note.uid).iter().chain([&note.uid]) {
            let row = cstring_lossy(row);
            // SAFETY: a live cache and a NUL-terminated string.
            marked &= unsafe {
                e_cache_set_offline_state(
                    cache,
                    row.as_ptr(),
                    note.pending.offline_state(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            } != GFALSE;
        }
        note.parked = !marked;
        true
    };
    // SAFETY: the contract of this function.
    if unsafe { update(cache, |notes| notes.retain_mut(mark)) }.is_none() {
        tracing::warn!("could not store the notes of the refused uploads");
    }
}

/// Changes the notes under the write lock of the cache. `None` if the cache did not store them.
///
/// # Safety
///
/// As [`pending`].
unsafe fn update<R>(cache: *mut ECache, change: impl FnOnce(&mut Vec<Refused>) -> R) -> Option<R> {
    // SAFETY: a live cache. The lock is recursive, and this function always unlocks it.
    unsafe {
        e_cache_lock(cache, E_CACHE_LOCK_WRITE);
        let earlier = read(cache);
        let mut notes = earlier.clone();
        let result = change(&mut notes);
        let stored = notes == earlier || write(cache, &notes);
        e_cache_unlock(cache, E_CACHE_UNLOCK_COMMIT);
        stored.then_some(result)
    }
}

/// # Safety
///
/// As [`pending`].
unsafe fn read(cache: *mut ECache) -> Vec<Refused> {
    // SAFETY: a live cache; the call gives an owned string or NULL.
    let text = unsafe { take_string(e_cache_dup_key(cache, KEY.as_ptr(), ptr::null_mut())) };
    text.and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// # Safety
///
/// As [`pending`].
unsafe fn write(cache: *mut ECache, notes: &[Refused]) -> bool {
    let Ok(text) = serde_json::to_string(notes) else {
        return false;
    };
    let text = cstring_lossy(&text);
    // SAFETY: a live cache and NUL-terminated strings.
    unsafe { e_cache_set_key(cache, KEY.as_ptr(), text.as_ptr(), ptr::null_mut()) != GFALSE }
}

/// # Safety
///
/// As [`pending`].
pub(crate) unsafe fn offline_state(cache: *mut ECache, uid: &str) -> EOfflineState {
    let uid = cstring_lossy(uid);
    // SAFETY: a live cache and a NUL-terminated string.
    unsafe { e_cache_get_offline_state(cache, uid.as_ptr(), ptr::null_mut(), ptr::null_mut()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_save_lists_only_its_own_objects() {
        ClientSave::saved("before".to_owned(), Some("old"));
        let save = ClientSave::start();
        ClientSave::saved("C1".to_owned(), Some("old"));
        drop(save);

        let save = ClientSave::start();
        ClientSave::saved("C2".to_owned(), None);
        ClientSave::saved("C3".to_owned(), Some("C3"));
        ClientSave::saved("C2".to_owned(), Some("C9"));
        ClientSave::saved("C4".to_owned(), Some("no-id@example.com"));
        let saved = save.finish();
        assert_eq!(saved.uids, ["C2", "C3", "C4"]);
        assert_eq!(saved.removed_rows, ["C9"]);
        assert!(!ClientSave::runs());
        assert_eq!(ClientSave::start().finish(), Saved::new());
    }
}
