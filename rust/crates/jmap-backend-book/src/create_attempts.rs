// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The tries to create a contact that the user added offline.
//!
//! The server can make the card although its answer gets lost. The next upload
//! must then find that card. Thus the cache keeps the JSContact `uid` of the
//! first try until the contact has its server id. After that, the cache keeps
//! the server id, for a contact list that still names the offline uid.

use std::ffi::CString;
use std::ptr;

use eds_sys::{ECache, e_cache_dup_key, e_cache_set_key};
use glib_sys::GFALSE;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::take_string;
use jmap_book_sync::CreateAttempt;

fn key(uid: &str) -> CString {
    cstring_lossy(&format!("jmap-create-attempt:{uid}"))
}

/// The next try for the row `uid`. The cache then knows that a try started.
///
/// # Safety
///
/// `cache` must be a live `ECache`.
pub unsafe fn start(cache: *mut ECache, uid: &str) -> CreateAttempt {
    let key = key(uid);
    // SAFETY: a live cache; the call gives an owned string or NULL.
    let earlier = unsafe { take_string(e_cache_dup_key(cache, key.as_ptr(), ptr::null_mut())) };
    if let Some(uid) = earlier {
        return CreateAttempt { uid, again: true };
    }
    let first = CreateAttempt::first();
    let value = cstring_lossy(&first.uid);
    // SAFETY: a live cache and NUL-terminated strings.
    let stored = unsafe { e_cache_set_key(cache, key.as_ptr(), value.as_ptr(), ptr::null_mut()) };
    if stored == GFALSE {
        tracing::warn!(uid, "could not note the create of a contact");
    }
    first
}

fn server_id_key(uid: &str) -> CString {
    cstring_lossy(&format!("jmap-created-contact:{uid}"))
}

/// The server id of the contact that had the uid `uid` before its upload.
///
/// # Safety
///
/// As [`start`].
pub unsafe fn server_id(cache: *mut ECache, uid: &str) -> Option<String> {
    // SAFETY: a live cache; the call gives an owned string or NULL.
    unsafe {
        take_string(e_cache_dup_key(
            cache,
            server_id_key(uid).as_ptr(),
            ptr::null_mut(),
        ))
    }
}

/// Replaces the note of `uid` with the server id `id`.
///
/// A contact list of the same offline time names the contact by `uid`.
///
/// # Safety
///
/// As [`start`].
pub unsafe fn finish(cache: *mut ECache, uid: &str, id: Option<&str>) {
    if let Some(id) = id {
        let id = cstring_lossy(id);
        // SAFETY: a live cache and NUL-terminated strings.
        let stored = unsafe {
            e_cache_set_key(
                cache,
                server_id_key(uid).as_ptr(),
                id.as_ptr(),
                ptr::null_mut(),
            )
        };
        if stored == GFALSE {
            tracing::warn!(uid, "could not note the server id of a contact");
        }
    }
    // SAFETY: a live cache and a NUL-terminated string. NULL removes the key.
    let removed =
        unsafe { e_cache_set_key(cache, key(uid).as_ptr(), ptr::null(), ptr::null_mut()) };
    if removed == GFALSE {
        tracing::warn!(uid, "could not remove the note of a create");
    }
}
