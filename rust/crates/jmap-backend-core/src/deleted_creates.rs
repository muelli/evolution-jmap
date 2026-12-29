// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! New objects that the user deleted after a create whose answer got lost.
//!
//! The server can have such an object, but no row of the cache names it any
//! more. Without a note, the next refresh shows the object again.
//!
//! The notes are in a key of the cache, so they survive a restart.

use std::ptr;

use eds_sys::{
    E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT, ECache, e_cache_dup_key, e_cache_lock,
    e_cache_set_key, e_cache_unlock,
};
use glib_sys::GFALSE;
use jmap_client::Error;
use jmap_proto::error::method::{
    SERVER_FAIL, SERVER_PARTIAL_FAIL, SERVER_UNAVAILABLE, STATE_MISMATCH,
};
use serde::{Deserialize, Serialize};

use crate::error::cstring_lossy;
use crate::marshal::take_string;

const KEY: &std::ffi::CStr = c"jmap-deleted-creates";

/// How often the server can fail at the same removal before the client gives up.
const MAX_TRIES: u32 = 3;

/// An object that must go from the server if the server has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedCreate {
    /// The uid that the client gave to the object. It is not a JMAP id.
    pub uid: String,
    /// The title for a message to the user.
    pub title: String,
    /// The operation flags of the deletion.
    pub flags: u32,
    /// How often the server failed at the removal.
    pub tries: u32,
    /// The JMAP id, if the client knows it. Then a different object with the same uid stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The texts that the client sent, if an older object can have the same `uid`.
    #[serde(default)]
    pub sent: Vec<String>,
}

/// Adds `deleted`. Returns false if the cache did not store it.
///
/// # Safety
///
/// `cache` must be a live `ECache`.
#[must_use]
pub unsafe fn note(cache: *mut ECache, deleted: DeletedCreate) -> bool {
    // SAFETY: the contract of this function.
    unsafe {
        update(cache, |notes| {
            notes.retain(|note| note.uid != deleted.uid);
            notes.push(deleted);
        })
    }
}

/// Removes the note of `uid`, because the object is gone or the user made it again.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn forget(cache: *mut ECache, uid: &str) {
    // SAFETY: the contract of this function.
    if !unsafe { update(cache, |notes| notes.retain(|note| note.uid != uid)) } {
        tracing::warn!("could not remove the note of a deleted object");
    }
}

/// Takes the note of `uid`, because the user adds the object again.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn take(cache: *mut ECache, uid: &str) -> Option<DeletedCreate> {
    // SAFETY: the contract of this function. A refresh holds the lock of the cache
    // from its read of the notes to the last removal.
    unsafe {
        let note = all(cache).into_iter().find(|note| note.uid == uid)?;
        forget(cache, uid);
        Some(note)
    }
}

/// Whether a later refresh must try the removal of `deleted` again after `failure`.
///
/// This refresh must then stop, because it would show the object. `false` ends the
/// removal, because one note must not stop each refresh for good.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn try_again(cache: *mut ECache, deleted: &DeletedCreate, failure: &Error) -> bool {
    if is_unavailable(failure) {
        return true;
    }
    if is_lasting(failure) || deleted.tries + 1 >= MAX_TRIES {
        return false;
    }
    let mut next = deleted.clone();
    next.tries += 1;
    // SAFETY: the contract of this function.
    unsafe { note(cache, next) }
}

/// Whether the server did not work on the request, so that each other request also fails.
fn is_unavailable(failure: &Error) -> bool {
    failure.is_rate_limited()
        || failure.is_unauthorized()
        || match failure {
            Error::Transport(_)
            | Error::Unreachable(_)
            | Error::Cancelled
            | Error::OAuthTokenRefused { .. } => true,
            Error::Http { status, .. } => (502..=504).contains(status),
            Error::Method(error) => error.error_type == SERVER_UNAVAILABLE,
            Error::Set(error) => error.error_type == SERVER_UNAVAILABLE,
            _ => false,
        }
}

/// Whether the server gives the same answer to the same request again.
fn is_lasting(failure: &Error) -> bool {
    let error_type = match failure {
        Error::Method(error) => &error.error_type,
        Error::Set(error) => &error.error_type,
        _ => return false,
    };
    ![SERVER_FAIL, SERVER_PARTIAL_FAIL, STATE_MISMATCH].contains(&error_type.as_str())
}

/// Removes each note, because the notes are for a different server.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn forget_all(cache: *mut ECache) {
    // SAFETY: the contract of this function.
    if !unsafe { update(cache, Vec::clear) } {
        tracing::warn!("could not remove the notes of the deleted objects");
    }
}

/// The notes, the oldest one first.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn all(cache: *mut ECache) -> Vec<DeletedCreate> {
    // SAFETY: a live cache; the call gives an owned string or NULL.
    let text = unsafe { take_string(e_cache_dup_key(cache, KEY.as_ptr(), ptr::null_mut())) };
    text.and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Changes the notes under the write lock of the cache. Returns false if the cache did not store them.
///
/// # Safety
///
/// As [`note`].
unsafe fn update(cache: *mut ECache, change: impl FnOnce(&mut Vec<DeletedCreate>)) -> bool {
    // SAFETY: a live cache and NUL-terminated strings. The lock is recursive, and this
    // function always unlocks it.
    unsafe {
        e_cache_lock(cache, E_CACHE_LOCK_WRITE);
        let earlier = all(cache);
        let mut notes = earlier.clone();
        change(&mut notes);
        let stored = notes == earlier
            || serde_json::to_string(&notes).is_ok_and(|text| {
                let text = cstring_lossy(&text);
                e_cache_set_key(cache, KEY.as_ptr(), text.as_ptr(), ptr::null_mut()) != GFALSE
            });
        e_cache_unlock(cache, E_CACHE_UNLOCK_COMMIT);
        stored
    }
}
