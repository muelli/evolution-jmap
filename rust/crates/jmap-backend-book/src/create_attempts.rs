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

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ffi::CString;
use std::ptr;
use std::sync::Mutex;

use eds_sys::{
    E_CACHE_ERROR_NOT_FOUND, E_CACHE_INCLUDE_DELETED, EBookCache, ECache, e_book_cache_get_contact,
    e_book_cache_get_contact_extra, e_book_cache_search_uids, e_book_cache_set_contact_extra,
    e_cache_contains, e_cache_dup_key, e_cache_error_quark, e_cache_set_key,
};
use glib_sys::{GFALSE, g_clear_error, g_error_matches, g_free, g_slist_free_full};
use jmap_backend_core::deleted_creates;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::poison::lock;
use jmap_backend_core::refused_uploads;
use jmap_book_sync::{CreateAttempt, edit_base, own_uid};

use crate::marshal::{self, ListMember};

/// The most online creates that [`OnlineCreates`] keeps.
const MAX_ONLINE_CREATES: usize = 64;

/// The most vCards that [`sent`] gives for one contact.
const MAX_SENT: usize = 4;

/// The most contacts that [`ImportedContacts`] keeps.
const MAX_IMPORTED: usize = 20_000;

/// The most contact lists that wait in [`ImportedContacts`].
const MAX_WAITING_LISTS: usize = 1_000;

/// The contacts that were added online, for the contact lists that name them by their `UID`.
///
/// A file can hold a contact and a list that names it, in each order.
#[derive(Default)]
pub struct ImportedContacts(Mutex<Imported>);

#[derive(Default)]
struct Imported {
    /// The server id of each contact, by its `UID`.
    ids: HashMap<String, String>,
    /// The lists that came before a contact of theirs, by their server id.
    lists: HashMap<String, WaitingList>,
    /// The `UID` that each contact had in its file, by the `UID` that it got here.
    renamed: HashMap<String, String>,
    /// The entries of `renamed` in the other direction.
    new_uids: HashMap<String, String>,
}

#[derive(Default)]
struct WaitingList {
    /// Each member that the server does not have yet, by its `UID`.
    waits: HashMap<String, ListMember>,
    /// The members that the server has now, each with its server id.
    found: Vec<ListMember>,
    /// Whether a member came after the last [`ImportedContacts::take_found`].
    grows: bool,
}

impl ImportedContacts {
    /// Notes that the server gave the contact `uid` the id `id`.
    ///
    /// Gives `true` if this was the last contact that a list waited for.
    pub fn note(&self, uid: String, id: String) -> bool {
        let mut imported = lock(&self.0);
        // A list can also name the contact by its `UID` in the file.
        let in_file = imported.renamed.remove(&uid);
        let mut complete = false;
        for uid in in_file.into_iter().chain([uid]) {
            for list in imported.lists.values_mut() {
                if let Some(mut member) = list.waits.remove(&uid) {
                    member.uid.clone_from(&id);
                    list.found.push(member);
                    list.grows = true;
                    complete |= list.waits.is_empty();
                }
            }
            if imported.ids.len() >= MAX_IMPORTED {
                imported.ids.clear();
            }
            imported.ids.insert(uid, id.clone());
        }
        complete
    }

    /// Notes that the contact `uid` of a file gets the `UID` `new` here.
    pub fn rename(&self, uid: String, new: String) {
        let mut imported = lock(&self.0);
        if imported.renamed.len() >= MAX_IMPORTED {
            imported.renamed.clear();
            imported.new_uids.clear();
        }
        imported.new_uids.insert(uid.clone(), new.clone());
        imported.renamed.insert(new, uid);
    }

    /// The `UID` that the last contact with the `UID` `uid` in its file got here.
    pub fn new_uid(&self, uid: &str) -> Option<String> {
        lock(&self.0).new_uids.get(uid).cloned()
    }

    /// The server id of the contact that was added as `uid`.
    pub fn server_id(&self, uid: &str) -> Option<String> {
        lock(&self.0).ids.get(uid).cloned()
    }

    /// Forgets the server id of `uid`, so that a list waits for the next contact `uid`.
    pub fn forget_contact(&self, uid: &str) {
        lock(&self.0).ids.remove(uid);
    }

    /// Notes that the list `list` on the server does not name `members`.
    ///
    /// Each member has the `UID` of a contact that can still come. Gives `true` if all of
    /// them came already.
    pub fn wait(&self, list: String, members: Vec<ListMember>) -> bool {
        if members.is_empty() {
            return false;
        }
        let mut imported = lock(&self.0);
        let mut waiting = WaitingList::default();
        for mut member in members {
            match imported.ids.get(&member.uid) {
                Some(id) => {
                    member.uid.clone_from(id);
                    waiting.found.push(member);
                }
                None => {
                    waiting.waits.insert(member.uid.clone(), member);
                }
            }
        }
        if imported.lists.len() >= MAX_WAITING_LISTS {
            imported.lists.clear();
        }
        let is_complete = waiting.waits.is_empty();
        imported.lists.insert(list, waiting);
        is_complete
    }

    /// Takes the members that came after their list, by the server id of the list.
    ///
    /// Leaves an incomplete list that got a member after the last call. The import can
    /// still run, and each write of a long list is slow.
    pub fn take_found(&self) -> Vec<(String, Vec<ListMember>)> {
        let mut imported = lock(&self.0);
        let mut found = Vec::new();
        imported.lists.retain(|list, waiting| {
            let grows = std::mem::take(&mut waiting.grows) && !waiting.waits.is_empty();
            if !grows && !waiting.found.is_empty() {
                found.push((list.clone(), std::mem::take(&mut waiting.found)));
            }
            !waiting.waits.is_empty()
        });
        found
    }

    /// Gives `members` back, because the server can take them later.
    pub fn give_back(&self, list: String, members: Vec<ListMember>) {
        let mut imported = lock(&self.0);
        imported
            .lists
            .entry(list)
            .or_default()
            .found
            .extend(members);
    }

    /// Forgets each contact and list. A different server has other ids.
    pub fn forget(&self) {
        *lock(&self.0) = Imported::default();
    }
}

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
                ..CreateAttempt::first()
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

/// The JSContact `uid` of a create of the row `uid` that has no usable answer.
///
/// # Safety
///
/// As [`start`].
pub unsafe fn unanswered(cache: *mut ECache, uid: &str) -> Option<String> {
    // SAFETY: a live cache; the call gives an owned string or NULL.
    unsafe { take_string(e_cache_dup_key(cache, key(uid).as_ptr(), ptr::null_mut())) }
}

fn sent_key(uid: &str) -> CString {
    cstring_lossy(&format!("jmap-create-sent:{uid}"))
}

/// The vCards that the creates of the row `uid` sent, for a contact with a `uid` of its own.
///
/// # Safety
///
/// As [`start`].
pub unsafe fn sent(cache: *mut ECache, uid: &str) -> Vec<String> {
    // SAFETY: a live cache; the call gives an owned string or NULL.
    let text = unsafe {
        take_string(e_cache_dup_key(
            cache,
            sent_key(uid).as_ptr(),
            ptr::null_mut(),
        ))
    };
    text.and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Notes `vcards` for [`sent`]. An empty list removes the note.
///
/// # Safety
///
/// As [`start`].
unsafe fn note_sent(cache: *mut ECache, uid: &str, vcards: &[String]) {
    let text = (!vcards.is_empty())
        .then(|| serde_json::to_string(vcards).ok())
        .flatten()
        .map(|text| cstring_lossy(&text));
    let value = text.as_ref().map_or(ptr::null(), |text| text.as_ptr());
    // SAFETY: a live cache, a NUL-terminated key, and a NUL-terminated string or NULL.
    let stored = unsafe { e_cache_set_key(cache, sent_key(uid).as_ptr(), value, ptr::null_mut()) };
    if stored == GFALSE {
        tracing::warn!(uid, "could not note the content of a new contact");
    }
}

/// Removes the note of the create of the row `uid`.
///
/// # Safety
///
/// As [`start`].
pub unsafe fn forget(cache: *mut ECache, uid: &str) {
    // SAFETY: a live cache and a NUL-terminated string. NULL removes the key.
    let removed =
        unsafe { e_cache_set_key(cache, key(uid).as_ptr(), ptr::null(), ptr::null_mut()) };
    if removed == GFALSE {
        tracing::warn!(uid, "could not remove the note of a create");
    }
    // SAFETY: the contract of this function.
    unsafe {
        if !sent(cache, uid).is_empty() {
            note_sent(cache, uid, &[]);
        }
    }
}

/// The next try for the row `uid` with the content `vcard`. The cache then knows that a
/// try started.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`.
pub unsafe fn start(cache: *mut EBookCache, uid: &str, vcard: Option<&str>) -> CreateAttempt {
    // SAFETY: the contract of this function.
    let earlier = unsafe { start_sent(cache.cast(), uid, vcard) };
    // SAFETY: the contract of this function.
    let shown = unsafe { shown_beside(cache, &earlier) };
    let cache = cache.cast();
    let key = key(uid);
    // SAFETY: the contract of this function.
    let unanswered = unsafe { unanswered(cache, uid) };
    let again = unanswered.is_some() || !earlier.is_empty();
    let mut attempt = CreateAttempt {
        again,
        sent: earlier,
        shown,
        ..CreateAttempt::first()
    };
    if again {
        // SAFETY: the contract of this function.
        unsafe {
            attempt.deleted = refused_uploads::deletions(cache);
            attempt.edited = refused_uploads::edits(cache);
        }
    }
    if let Some(uid) = unanswered {
        attempt.uid = uid;
        return attempt;
    }
    let value = cstring_lossy(&attempt.uid);
    // SAFETY: a live cache and NUL-terminated strings.
    let stored = unsafe { e_cache_set_key(cache, key.as_ptr(), value.as_ptr(), ptr::null_mut()) };
    if stored == GFALSE {
        tracing::warn!(uid, "could not note the create of a contact");
    }
    attempt
}

/// Notes that a create of the row `uid` sends `vcard`, and gives what the earlier ones sent.
///
/// A contact with no `uid` of its own needs no note, because no older card has its `uid`.
///
/// # Safety
///
/// As [`start`].
unsafe fn start_sent(cache: *mut ECache, uid: &str, vcard: Option<&str>) -> Vec<String> {
    // The stamp never goes to the server.
    let Some(vcard) = vcard.map(|vcard| edit_base::unstamp(vcard).0) else {
        return Vec::new();
    };
    let Some(own) = own_uid(&vcard) else {
        return Vec::new();
    };
    // SAFETY: the contract of this function.
    unsafe {
        let noted = sent(cache, uid);
        let mut earlier = noted.clone();
        // The user deleted this contact before. The server can still have its card.
        if let Some(deleted) = deleted_creates::take(cache, &own) {
            earlier.extend(deleted.sent);
        }
        let mut all = earlier.clone();
        // A try that did not reach the server keeps the vCard of the try before it.
        if !all.contains(&vcard) {
            all.push(vcard);
        }
        let extra = all.len().saturating_sub(MAX_SENT);
        all.drain(..extra);
        if all != noted {
            note_sent(cache, uid, &all);
        }
        earlier
    }
}

/// The uids of the cache, or none if there is no earlier try that `sent` something.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`.
pub unsafe fn shown_beside(cache: *mut EBookCache, sent: &[String]) -> BTreeSet<String> {
    if sent.is_empty() {
        return BTreeSet::new();
    }
    let mut list = ptr::null_mut();
    // SAFETY: a live cache and a valid out pointer. NULL finds each contact. This
    // function owns the list and its strings.
    unsafe {
        e_book_cache_search_uids(
            cache,
            ptr::null(),
            &mut list,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let uids = std::iter::successors(list.as_ref(), |link| link.next.as_ref())
            .filter_map(|link| read_string(link.data.cast()))
            .collect();
        g_slist_free_full(list, Some(g_free));
        uids
    }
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

/// Notes `id` as the server id of the contact `uid`.
///
/// # Safety
///
/// As [`start`].
pub unsafe fn note_server_id(cache: *mut ECache, uid: &str, id: &str) {
    let (key, id) = (server_id_key(uid), cstring_lossy(id));
    // SAFETY: a live cache and NUL-terminated strings.
    let stored = unsafe { e_cache_set_key(cache, key.as_ptr(), id.as_ptr(), ptr::null_mut()) };
    if stored == GFALSE {
        tracing::warn!(uid, "could not note the server id of a contact");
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
        let uploaded = take_string(extra);
        // EDS looks for the row and then reads it. If the row goes between the two, EDS
        // reports no error and no content.
        let gone = gone != GFALSE
            || uploaded.is_none()
                && e_cache_contains(cache.cast(), uid.as_ptr(), E_CACHE_INCLUDE_DELETED) == GFALSE;
        (uploaded, gone)
    };
    if gone {
        Row::Gone
    } else {
        Row::Waits { uploaded }
    }
}

/// The content of the row `uid`.
///
/// # Safety
///
/// As [`row`].
pub unsafe fn content(cache: *mut EBookCache, uid: &str) -> Option<String> {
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
        let vcard = marshal::vcard_from_contact(contact);
        marshal::contact_unref(contact);
        vcard
    }
}

/// Whether the address book shows the contact `uid`. A row that waits for its deletion
/// does not count.
///
/// # Safety
///
/// As [`row`].
pub unsafe fn is_shown(cache: *mut EBookCache, uid: &str) -> bool {
    // SAFETY: the contract of this function.
    unsafe { content(cache, uid) }.is_some()
}

/// Replaces the note of `uid` with the server id `id`.
///
/// A contact list of the same offline time names the contact by `uid`.
///
/// # Safety
///
/// As [`row`].
pub unsafe fn finish(cache: *mut EBookCache, uid: &str, id: Option<&str>) {
    // SAFETY: the contract of this function.
    unsafe {
        let uploaded = id.and_then(|_| content(cache, uid));
        finish_with(cache, uid, id, uploaded.as_deref());
    }
}

/// [`finish`] for a row that had the content `uploaded` at its upload.
///
/// The row keeps `uploaded`, because it has no server version of its own. Until EDS
/// removes the row, another save of it must send only what differs from `uploaded`.
/// If the cache cannot store `id` or `uploaded`, the note of the create stays.
///
/// # Safety
///
/// As [`row`].
pub unsafe fn finish_with(
    cache: *mut EBookCache,
    uid: &str,
    id: Option<&str>,
    uploaded: Option<&str>,
) {
    // SAFETY: a live cache and NUL-terminated strings.
    let unmarked = unsafe {
        if let Some(id) = id {
            note_server_id(cache.cast(), uid, id);
        }
        // The mark tells the next save to edit the card with this id.
        if let Some(uploaded) = uploaded
            && server_id(cache.cast(), uid).as_deref() == id
        {
            e_book_cache_set_contact_extra(
                cache,
                cstring_lossy(uid).as_ptr(),
                cstring_lossy(uploaded).as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
        id.is_some() && row(cache, uid) == (Row::Waits { uploaded: None })
    };
    if unmarked {
        // The next upload creates this row again. Only the note then finds the card.
        tracing::warn!(uid, "could not mark a contact as uploaded");
        return;
    }
    // SAFETY: the contract of this function.
    unsafe { forget(cache.cast(), uid) };
}
