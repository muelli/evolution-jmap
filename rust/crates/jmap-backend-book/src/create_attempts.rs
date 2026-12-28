// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The tries to create a contact that the user added offline.
//!
//! The server can make the card although its answer gets lost. The next upload
//! must then find that card. Thus the cache keeps the JSContact `uid` of the
//! first try until the contact has its server id. After that, the cache keeps
//! the server id, for a contact list that still names the offline uid.
//!
//! A contact that the user adds online has no row, so [`OnlineCreates`] keeps its tries.

use std::collections::VecDeque;
use std::ffi::CString;
use std::ptr;
use std::sync::Mutex;

use eds_sys::{
    E_CACHE_ERROR_NOT_FOUND, EBookCache, ECache, e_book_cache_get_contact,
    e_book_cache_get_contact_extra, e_book_cache_set_contact_extra, e_cache_dup_key,
    e_cache_error_quark, e_cache_set_key,
};
use glib_sys::{GFALSE, g_clear_error, g_error_matches};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::take_string;
use jmap_backend_core::poison::lock;
use jmap_book_sync::CreateAttempt;

use crate::marshal;

/// The most online creates that [`OnlineCreates`] keeps.
const MAX_ONLINE_CREATES: usize = 64;

/// The tries to create a contact online, each with its content and JSContact `uid`.
///
/// After an error, the user can click Save again. The contact editor sends no
/// `UID`, and EDS then makes a new one for each click. Thus only the content
/// shows that it is the same contact.
#[derive(Default)]
pub struct OnlineCreates(Mutex<VecDeque<(String, String)>>);

impl OnlineCreates {
    /// The next try for a contact with the [`content_key`](jmap_book_sync::content_key) `content`.
    pub fn start(&self, content: &str) -> CreateAttempt {
        let mut creates = lock(&self.0);
        if let Some((_, uid)) = creates.iter().find(|(earlier, _)| earlier == content) {
            return CreateAttempt {
                uid: uid.clone(),
                again: true,
                same: true,
            };
        }
        let first = CreateAttempt::first();
        if creates.len() >= MAX_ONLINE_CREATES {
            creates.pop_front();
        }
        creates.push_back((content.to_owned(), first.uid.clone()));
        first
    }

    /// Forgets the tries for `content`, because the server gave a usable answer.
    pub fn finish(&self, content: &str) {
        lock(&self.0).retain(|(earlier, _)| earlier != content);
    }
}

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
        return CreateAttempt {
            uid,
            again: true,
            same: false,
        };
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

/// The row of an offline contact in the cache.
#[derive(Debug, PartialEq, Eq)]
pub enum Row {
    /// EDS removed the row, because the upload of the contact ended or the user deleted it.
    Gone,
    /// The row is there. `uploaded` is its content at the end of a successful upload.
    Waits { uploaded: Option<String> },
}

/// The state of the row `uid`.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`.
pub unsafe fn row(cache: *mut EBookCache, uid: &str) -> Row {
    let (mut extra, mut error) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: a live cache and valid out pointers. The call gives an owned string and error.
    let (uploaded, gone) = unsafe {
        let uid = cstring_lossy(uid);
        e_book_cache_get_contact_extra(
            cache,
            uid.as_ptr(),
            &mut extra,
            ptr::null_mut(),
            &mut error,
        );
        let gone = g_error_matches(error, e_cache_error_quark(), E_CACHE_ERROR_NOT_FOUND as i32);
        g_clear_error(&mut error);
        (take_string(extra), gone != GFALSE)
    };
    if gone {
        Row::Gone
    } else {
        Row::Waits { uploaded }
    }
}

/// Notes the content of the row `uid` in the row, which has no server version of its own.
///
/// EDS removes the row a moment later. Until then, another save of the row must
/// send only what differs from this content.
///
/// # Safety
///
/// As [`row`].
unsafe fn note_uploaded(cache: *mut EBookCache, uid: &str) {
    let uid = cstring_lossy(uid);
    let mut contact = ptr::null_mut();
    // SAFETY: a live cache and NUL-terminated strings. This function owns `contact`.
    unsafe {
        e_book_cache_get_contact(
            cache,
            uid.as_ptr(),
            GFALSE,
            &mut contact,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if let Some(vcard) = marshal::vcard_from_contact(contact) {
            e_book_cache_set_contact_extra(
                cache,
                uid.as_ptr(),
                cstring_lossy(&vcard).as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
        marshal::contact_unref(contact);
    }
}

/// Replaces the note of `uid` with the server id `id`.
///
/// A contact list of the same offline time names the contact by `uid`.
///
/// # Safety
///
/// As [`row`].
pub unsafe fn finish(cache: *mut EBookCache, uid: &str, id: Option<&str>) {
    if id.is_some() {
        // SAFETY: the contract of this function.
        unsafe { note_uploaded(cache, uid) };
    }
    let cache = cache.cast::<ECache>();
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
