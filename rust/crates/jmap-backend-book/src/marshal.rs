// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Marshaling between Rust types and `EBookMetaBackend` C representations.
//! Allocates with GLib and transfers ownership to callers per EDS contracts.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::{iter, ptr};

use eds_sys::compat::e_vcard_to_string_without_loss;
use eds_sys::{
    E_CONTACT_UID, EBookMetaBackendInfo, EContact, EVCard, EVCardAttribute,
    e_book_meta_backend_info_free, e_book_meta_backend_info_new, e_contact_get_const,
    e_contact_new_from_vcard, e_contact_set, e_vcard_append_attribute,
    e_vcard_append_attribute_with_value, e_vcard_attribute_add_param_with_value,
    e_vcard_attribute_add_value, e_vcard_attribute_copy, e_vcard_attribute_get_name,
    e_vcard_attribute_get_param, e_vcard_attribute_get_value, e_vcard_attribute_new,
    e_vcard_attribute_param_new, e_vcard_attribute_remove_param, e_vcard_attribute_remove_values,
    e_vcard_get_attributes, e_vcard_remove_attribute,
};
use glib_sys::{GSList, g_filename_from_uri, g_free, g_slist_delete_link, g_slist_prepend, gchar};
use gobject_sys::g_object_unref;
use jmap_backend_core::marshal::{dup_string, read_string, take_string};
use jmap_backend_core::owned::Owned;

use jmap_book_sync::{ContactInfo, NamedMember, edit_base, named_members};

/// Replaces interior NUL bytes with U+FFFD so C strings do not truncate payloads.
fn c_string(text: &str) -> CString {
    match CString::new(text) {
        Ok(string) => string,
        Err(_) => CString::new(text.replace('\0', "\u{fffd}"))
            .expect("a string with every NUL replaced has no NUL left"),
    }
}

/// Wraps `infos` as an allocated `GSList` of `EBookMetaBackendInfo`. The extra of
/// each node is its vCard: EDS stores it with the contact as the base of an edit.
/// The object carries the stamp of that base (see [`edit_base`]).
pub fn info_list(infos: &[ContactInfo]) -> *mut GSList {
    let mut list = ptr::null_mut();
    // Prepending is O(1); iterate in reverse order to preserve input sequence.
    for info in infos.iter().rev() {
        let uid = c_string(&info.uid);
        let revision = c_string(&info.revision);
        let object = c_string(&stamped(info));
        let extra = c_string(&info.vcard);
        // SAFETY: Pointers are valid for the call, which copies them.
        let node = unsafe {
            e_book_meta_backend_info_new(
                uid.as_ptr(),
                revision.as_ptr(),
                object.as_ptr(),
                extra.as_ptr(),
            )
        };
        // SAFETY: `list` is a valid GSList and `node` is a fresh allocation.
        list = unsafe { g_slist_prepend(list, node.cast()) };
    }
    list
}

/// The vCard of `info` with the stamp of its revision.
pub fn stamped(info: &ContactInfo) -> String {
    edit_base::stamp(&info.vcard, "VCARD", &info.revision)
}

/// Adds the server versions that the cache keeps to the extra of each node of `list`.
///
/// `cached` gives the cached extra for a UID. Without it, an editor that is open
/// across this refresh has no base for its save.
///
/// # Safety
///
/// `list` must be null or a valid `GSList` of `EBookMetaBackendInfo` that [`info_list`] made.
pub unsafe fn keep_versions(list: *mut GSList, cached: impl Fn(*const gchar) -> Option<String>) {
    let mut link = list;
    while !link.is_null() {
        // SAFETY: the caller guarantees a valid list of infos with GLib-allocated strings.
        unsafe {
            if let Some(info) = (*link).data.cast::<EBookMetaBackendInfo>().as_mut()
                && let Some(current) = read_string(info.extra)
                && let Some(previous) = cached(info.uid)
            {
                g_free(info.extra.cast());
                info.extra = dup_string(&edit_base::extra(&current, Some(&previous)));
            }
            link = (*link).next;
        }
    }
}

/// Removes the nodes of `list` that the cache holds in the same server version.
///
/// The changes after an own save report the saved object again. EDS loads each node
/// again and notifies each open view, so leave these nodes out. `cached` gives
/// the cached extra for a UID. Returns the new head of the list.
///
/// # Safety
///
/// `list` must be null or a valid `GSList` of `EBookMetaBackendInfo` that [`info_list`] made.
pub unsafe fn drop_cached(
    list: *mut GSList,
    cached: impl Fn(*const gchar) -> Option<String>,
) -> *mut GSList {
    // SAFETY: the contract of this function. `drop_infos` gives live infos with valid strings.
    unsafe {
        drop_infos(list, |info| {
            read_string(info.extra).is_some_and(|current| {
                let current = edit_base::versions_of(&current).first().cloned();
                current.is_some()
                    && cached(info.uid).is_some_and(|previous| {
                        edit_base::versions_of(&previous).first().cloned() == current
                    })
            })
        })
    }
}

/// Removes the nodes of `list` with a UID in `uids`. Returns the new head of the list.
///
/// # Safety
///
/// As [`drop_cached`].
pub unsafe fn drop_uids(list: *mut GSList, uids: &HashSet<String>) -> *mut GSList {
    // SAFETY: as in `drop_cached`.
    unsafe {
        drop_infos(list, |info| {
            read_string(info.uid).is_some_and(|uid| uids.contains(&uid))
        })
    }
}

/// # Safety
///
/// As [`drop_cached`].
unsafe fn drop_infos(
    list: *mut GSList,
    drops: impl Fn(&EBookMetaBackendInfo) -> bool,
) -> *mut GSList {
    let mut head = list;
    let mut link = list;
    while !link.is_null() {
        // SAFETY: the caller guarantees a valid list of infos with GLib-allocated strings.
        unsafe {
            let next = (*link).next;
            let info = (*link).data.cast::<EBookMetaBackendInfo>();
            if info.as_ref().is_some_and(&drops) {
                head = g_slist_delete_link(head, link);
                e_book_meta_backend_info_free(info.cast());
            }
            link = next;
        }
    }
    head
}

/// Wraps removed `uids` as a `GSList` of `EBookMetaBackendInfo` with only the `uid` set.
pub fn removed_info_list(uids: &[String]) -> *mut GSList {
    let mut list = ptr::null_mut();
    for uid in uids.iter().rev() {
        let uid = c_string(uid);
        // SAFETY: `uid` is valid for the call, which copies it; NULL is allowed for other fields.
        let node = unsafe {
            e_book_meta_backend_info_new(uid.as_ptr(), ptr::null(), ptr::null(), ptr::null())
        };
        // SAFETY: As in `info_list`.
        list = unsafe { g_slist_prepend(list, node.cast()) };
    }
    list
}

/// Parses a vCard string into a new `EContact`, or NULL if invalid or missing `BEGIN:VCARD`.
pub fn contact_from_vcard(vcard: &str) -> *mut EContact {
    tracing::trace!(vcard, "vCard text for EDS");
    if !looks_like_vcard(vcard) {
        return ptr::null_mut();
    }
    let text = c_string(vcard);
    // SAFETY: `text` is a valid NUL-terminated string for the duration of the call.
    unsafe { e_contact_new_from_vcard(text.as_ptr()) }
}

fn looks_like_vcard(vcard: &str) -> bool {
    vcard
        .trim_start()
        .lines()
        .next()
        .is_some_and(|line| line.trim_end().eq_ignore_ascii_case("BEGIN:VCARD"))
}

/// Formats `contact` to vCard text with no property or parameter lost.
///
/// A vCard 4.0 card can stay vCard 4.0: `jmap-vcard` reads both versions.
///
/// # Safety
///
/// `contact` must be a valid `EContact`.
pub unsafe fn vcard_from_contact(contact: *mut EContact) -> Option<String> {
    if contact.is_null() {
        return None;
    }
    // SAFETY: EContact derives from EVCard; caller takes ownership of the returned string.
    unsafe {
        let raw = e_vcard_to_string_without_loss(contact.cast::<EVCard>());
        if raw.is_null() {
            return None;
        }
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        g_free(raw.cast());
        tracing::trace!(vcard = %text, "vCard text from EDS");
        Some(text)
    }
}

/// Extracts the contact's `UID` field, returning `None` if missing or empty.
///
/// # Safety
///
/// `contact` must be a valid `EContact`.
pub unsafe fn contact_uid(contact: *mut EContact) -> Option<String> {
    if contact.is_null() {
        return None;
    }
    // SAFETY: The returned string is valid until the contact is mutated.
    let uid = unsafe { e_contact_get_const(contact, E_CONTACT_UID).cast::<gchar>() };
    if uid.is_null() {
        return None;
    }
    // SAFETY: a non-NULL UID from `e_contact_get_const` is a NUL-terminated string. Nothing
    // changes the contact before the copy.
    let uid = unsafe { CStr::from_ptr(uid) }
        .to_string_lossy()
        .into_owned();
    (!uid.is_empty()).then_some(uid)
}

/// The parameter that names the contact of a list member.
const MEMBER_UID: &CStr = c"X-EVOLUTION-DEST-CONTACT-UID";

/// The parameter with the address of a list member.
const MEMBER_ADDRESS: &CStr = c"X-EVOLUTION-DEST-EMAIL";

/// The parameter with the name of a list member.
const MEMBER_NAME: &CStr = c"X-EVOLUTION-DEST-NAME";

/// The first value of the parameter `name` of `attribute`.
///
/// # Safety
///
/// `attribute` must be a live attribute.
unsafe fn param(attribute: *mut EVCardAttribute, name: &CStr) -> Option<String> {
    // SAFETY: a live attribute owns the list and its strings.
    unsafe {
        let values = e_vcard_attribute_get_param(attribute, name.as_ptr());
        read_string(values.as_ref()?.data.cast::<gchar>())
    }
}

/// Makes `attribute` name the contact `uid`.
///
/// # Safety
///
/// `attribute` must be a live attribute that nothing else uses.
unsafe fn add_member_uid(attribute: *mut EVCardAttribute, uid: &CStr) {
    // SAFETY: the attribute takes the new parameter.
    unsafe {
        let param = e_vcard_attribute_param_new(MEMBER_UID.as_ptr());
        e_vcard_attribute_add_param_with_value(attribute, param, uid.as_ptr());
    }
}

/// The attributes of `contact`. They live until it changes.
///
/// # Safety
///
/// `contact` must be NULL or a valid `EContact`.
unsafe fn attributes(contact: *mut EContact) -> Vec<*mut EVCardAttribute> {
    if contact.is_null() {
        return Vec::new();
    }
    // SAFETY: a valid contact owns the list and its attributes.
    unsafe {
        let attributes = e_vcard_get_attributes(contact.cast::<EVCard>());
        iter::successors(attributes.as_ref(), |link| link.next.as_ref())
            .map(|link| link.data.cast())
            .collect()
    }
}

/// The members of `contact` that name a contact: each attribute and its uid.
///
/// # Safety
///
/// `contact` must be NULL or a valid `EContact`. The attributes live until it changes.
unsafe fn member_attributes(contact: *mut EContact) -> Vec<(*mut EVCardAttribute, String)> {
    // SAFETY: the contract of this function. The attributes are live.
    unsafe {
        attributes(contact)
            .into_iter()
            .filter_map(|attribute| Some((attribute, param(attribute, MEMBER_UID)?)))
            .collect()
    }
}

/// The uid of each contact that the list `contact` names. Another contact names none.
///
/// # Safety
///
/// `contact` must be NULL or a valid `EContact`.
pub unsafe fn member_uids(contact: *mut EContact) -> BTreeSet<String> {
    // SAFETY: the contract of this function.
    let members = unsafe { member_attributes(contact) };
    members.into_iter().map(|(_, uid)| uid).collect()
}

/// Gives each member of the list `contact` the uid that `new_uids` has for its uid.
///
/// The new uid of a member can be the old uid of a different one, so this is one step.
///
/// # Safety
///
/// As [`member_uids`], and nothing else may use `contact`.
pub unsafe fn replace_member_uids(contact: *mut EContact, new_uids: &BTreeMap<String, String>) {
    // SAFETY: the attributes belong to `contact`. Each takes its new parameter and value.
    unsafe {
        for (attribute, old) in member_attributes(contact) {
            let Some(new) = new_uids.get(&old) else {
                continue;
            };
            let new = c_string(new);
            e_vcard_attribute_remove_param(attribute, MEMBER_UID.as_ptr());
            add_member_uid(attribute, &new);
            // The value of a member with no address is its uid.
            if take_string(e_vcard_attribute_get_value(attribute)).as_deref() == Some(&*old) {
                e_vcard_attribute_remove_values(attribute);
                e_vcard_attribute_add_value(attribute, new.as_ptr());
            }
        }
    }
}

/// A contact that a list names, or must name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListMember {
    pub uid: String,
    pub name: Option<String>,
    /// Empty for a member with no address.
    pub address: String,
    /// The JSContact `uid` of the contact, if the list names it.
    pub card_uid: Option<String>,
    /// Whether the server keeps the address in the list while it has no contact for it.
    pub address_is_kept: bool,
    /// Whether no different contact can have this uid.
    pub is_unique: bool,
}

impl ListMember {
    /// The uid, the name and the address.
    pub fn named(&self) -> NamedMember {
        NamedMember {
            uid: self.uid.clone(),
            name: self.name.clone(),
            address: self.address.clone(),
            card_uid: self.card_uid.clone(),
        }
    }
}

/// Whether a server can give `uid` as the id of a contact: a short one, such as a counter.
pub fn can_be_server_id(uid: &str) -> bool {
    let is_id_byte = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
    uid.len() <= 20 && uid.bytes().all(is_id_byte)
}

/// Each contact that the list `contact` names with an address or with its JSContact `uid`.
///
/// # Safety
///
/// As [`member_uids`].
pub unsafe fn list_members(contact: *mut EContact) -> Vec<ListMember> {
    // SAFETY: the contract of this function.
    let vcard = unsafe { vcard_from_contact(contact) };
    let members = vcard.map(|vcard| named_members(&vcard)).unwrap_or_default();
    members
        .into_iter()
        .map(|member| ListMember {
            is_unique: !can_be_server_id(&member.uid),
            uid: member.uid,
            name: member.name,
            address_is_kept: !member.address.is_empty(),
            address: member.address,
            card_uid: member.card_uid,
        })
        .collect()
}

/// The attribute of `list` with the address `address` and no contact.
///
/// # Safety
///
/// As [`member_uids`].
unsafe fn plain_address(list: *mut EContact, address: &str) -> Option<*mut EVCardAttribute> {
    // SAFETY: the contract of this function. The attributes are live.
    unsafe {
        attributes(list).into_iter().find(|attribute| {
            param(*attribute, MEMBER_UID).is_none()
                && param(*attribute, MEMBER_ADDRESS).as_deref() == Some(address)
        })
    }
}

/// Notes for each of `members` if the list `vcard` of the server has its address.
pub fn note_kept_addresses(vcard: &str, members: &mut [ListMember]) {
    // SAFETY: the call gives one new reference or NULL.
    let Some(list) = (unsafe { Owned::from_raw(contact_from_vcard(vcard)) }) else {
        return;
    };
    for member in members {
        // SAFETY: a live contact.
        member.address_is_kept = unsafe { plain_address(list.as_ptr(), &member.address) }.is_some();
    }
}

/// The list `vcard` with the contacts `members` in place of their addresses.
///
/// Leaves out a contact whose address is not in the list any more, because the user
/// removed it. Gives `None` if nothing changes. The server has no trace of a member with
/// no address, so the list always gets that contact.
pub fn name_members(vcard: &str, members: &[ListMember]) -> Option<String> {
    // SAFETY: the call gives one new reference or NULL.
    let list = unsafe { Owned::from_raw(contact_from_vcard(vcard)) }?;
    let mut changed = false;
    for member in members {
        let uid = c_string(&member.uid);
        // SAFETY: only this function uses the contact, which owns its attributes.
        unsafe {
            if let Some(attribute) = plain_address(list.as_ptr(), &member.address) {
                add_member_uid(attribute, &uid);
            } else if !member.address_is_kept && !member_uids(list.as_ptr()).contains(&member.uid) {
                let address = c_string(&member.address);
                let attribute = e_vcard_attribute_new(ptr::null(), c"EMAIL".as_ptr());
                add_member_uid(attribute, &uid);
                if !member.address.is_empty() {
                    let param = e_vcard_attribute_param_new(MEMBER_ADDRESS.as_ptr());
                    e_vcard_attribute_add_param_with_value(attribute, param, address.as_ptr());
                }
                if let Some(name) = &member.name {
                    let param = e_vcard_attribute_param_new(MEMBER_NAME.as_ptr());
                    e_vcard_attribute_add_param_with_value(
                        attribute,
                        param,
                        c_string(name).as_ptr(),
                    );
                }
                e_vcard_append_attribute_with_value(
                    list.as_ptr().cast(),
                    attribute,
                    address.as_ptr(),
                );
            } else {
                continue;
            }
        }
        changed = true;
    }
    // SAFETY: a live contact.
    changed.then(|| unsafe { vcard_from_contact(list.as_ptr()) })?
}

/// Sets the `UID` of `contact`.
///
/// # Safety
///
/// `contact` must be NULL or a live `EContact` that nothing else uses.
pub unsafe fn set_contact_uid(contact: *mut EContact, uid: &str) {
    if !contact.is_null() {
        // SAFETY: a live contact. The call copies the string.
        unsafe { e_contact_set(contact, E_CONTACT_UID, c_string(uid).as_ptr().cast()) }
    }
}

/// Drops a reference taken by [`contact_from_vcard`].
///
/// # Safety
///
/// `contact` must be NULL or a valid `EContact` reference owned by caller.
pub unsafe fn contact_unref(contact: *mut EContact) {
    if !contact.is_null() {
        // SAFETY: EContact is a GObject and caller owns the reference.
        unsafe { g_object_unref(contact.cast()) }
    }
}

/// The prefix of a photo URI that the meta backend reads from the disk before a save.
const LOCAL_PREFIX: &str = "file://";

/// The vCards of one write, as a NULL-terminated array that owns the changed texts.
pub struct VcardArray {
    texts: Vec<CString>,
    pointers: Vec<*const gchar>,
}

impl PartialEq for VcardArray {
    /// Whether both arrays have the same changed texts.
    fn eq(&self, other: &Self) -> bool {
        self.texts == other.texts
    }
}

impl VcardArray {
    /// The NULL-terminated array for a parent vfunc. It is valid while `self` lives.
    pub fn as_ptr(&self) -> *const *const gchar {
        self.pointers.as_ptr()
    }
}

/// `vcards` with [`without_unreadable_local_photos`] applied to each card, or `None`
/// when no card changes.
///
/// # Safety
///
/// As [`with_changes`].
pub unsafe fn with_readable_local_photos(
    vcards: *const *const gchar,
    cache_dir: Option<&Path>,
) -> Option<VcardArray> {
    // SAFETY: the contract of this function.
    unsafe {
        with_changes(vcards, |vcard| {
            without_unreadable_local_photos(vcard, cache_dir)
        })
    }
}

/// `vcards` with each text that `change` gives for a card, or `None` when no card changes.
///
/// # Safety
///
/// `vcards` must be NULL or a NULL-terminated array of valid strings that outlives the result.
pub unsafe fn with_changes(
    vcards: *const *const gchar,
    mut change: impl FnMut(&str) -> Option<String>,
) -> Option<VcardArray> {
    if vcards.is_null() {
        return None;
    }
    let mut texts = Vec::new();
    let mut pointers = Vec::new();
    let mut cursor = vcards;
    // SAFETY: the caller guarantees a NULL-terminated array of valid strings.
    unsafe {
        while !(*cursor).is_null() {
            let original = *cursor;
            match read_string(original).and_then(|vcard| change(&vcard)) {
                Some(changed) => {
                    let text = c_string(&changed);
                    pointers.push(text.as_ptr());
                    texts.push(text);
                }
                None => pointers.push(original),
            }
            cursor = cursor.add(1);
        }
    }
    if texts.is_empty() {
        return None;
    }
    pointers.push(ptr::null());
    Some(VcardArray { texts, pointers })
}

/// `vcard` without each `PHOTO` or `LOGO` whose `file:` URI cannot be read, or `None`
/// when the card keeps all of them.
///
/// The meta backend refuses the whole contact when it cannot read such a file.
/// A file in `cache_dir` is a photo that the cache stored from the server. It stays,
/// so that a damaged cache does not remove the photo on the server.
pub fn without_unreadable_local_photos(vcard: &str, cache_dir: Option<&Path>) -> Option<String> {
    if !vcard.contains(LOCAL_PREFIX) {
        return None;
    }
    // SAFETY: this function owns `contact`. Each attribute belongs to it until the removal.
    unsafe {
        let contact = Owned::from_raw(contact_from_vcard(vcard))?;
        let mut dropped = false;
        for photo in photos(contact.as_ptr()) {
            let Some(path) = photo.local_file else {
                continue;
            };
            let readable = path.as_deref().is_some_and(|path| {
                cache_dir.is_some_and(|dir| path.parent() == Some(dir)) || is_readable_file(path)
            });
            if !readable {
                tracing::warn!(
                    attribute = photo.name.as_str(),
                    "the local file of a contact photo cannot be read; the contact is saved without it"
                );
                e_vcard_remove_attribute(contact.as_ptr().cast(), photo.attribute);
                dropped = true;
            }
        }
        dropped
            .then(|| vcard_from_contact(contact.as_ptr()))
            .flatten()
    }
}

/// Gives `contact` the photos of `shown`, a newer row of the same contact, in place of
/// the photos whose file in `cache_dir` is gone.
///
/// EDS deletes the photo files of a row together with the row.
///
/// # Safety
///
/// `contact` and `shown` must be valid contacts, and nothing else may use `contact`.
pub unsafe fn replace_lost_photos(
    contact: *mut EContact,
    shown: *mut EContact,
    cache_dir: Option<&Path>,
) {
    // SAFETY: the contract of this function. `contact` takes the copy of an attribute.
    unsafe {
        let shown = photos(shown);
        let mut before = BTreeMap::new();
        for photo in photos(contact) {
            let index: &mut usize = before.entry(photo.name.clone()).or_default();
            let place = *index;
            *index += 1;
            let is_lost = photo.local_file.flatten().is_some_and(|path| {
                cache_dir.is_some_and(|dir| path.parent() == Some(dir)) && !is_readable_file(&path)
            });
            if !is_lost {
                continue;
            }
            let mut same_name = shown.iter().filter(|other| other.name == photo.name);
            if let Some(newer) = same_name.nth(place) {
                e_vcard_append_attribute(contact.cast(), e_vcard_attribute_copy(newer.attribute));
            }
            e_vcard_remove_attribute(contact.cast(), photo.attribute);
        }
    }
}

/// A `PHOTO` or `LOGO` of a contact.
struct Photo {
    attribute: *mut EVCardAttribute,
    /// In upper case.
    name: String,
    /// The file that a `file:` URI names, or `Some(None)` for a URI that names no file.
    local_file: Option<Option<PathBuf>>,
}

/// The photos and logos of `contact`. They live until it changes.
///
/// # Safety
///
/// `contact` must be NULL or a valid `EContact`.
unsafe fn photos(contact: *mut EContact) -> Vec<Photo> {
    // SAFETY: the contract of this function. The attributes and their names are live.
    unsafe {
        attributes(contact)
            .into_iter()
            .filter_map(|attribute| {
                let name = read_string(e_vcard_attribute_get_name(attribute))?.to_ascii_uppercase();
                (name == "PHOTO" || name == "LOGO").then(|| Photo {
                    attribute,
                    name,
                    local_file: local_file(attribute),
                })
            })
            .collect()
    }
}

/// As [`Photo::local_file`], for `attribute`.
///
/// # Safety
///
/// `attribute` must be a live attribute.
unsafe fn local_file(attribute: *mut EVCardAttribute) -> Option<Option<PathBuf>> {
    // SAFETY: the contract of this function. This function owns the two new strings.
    unsafe {
        if !param(attribute, c"VALUE")?.eq_ignore_ascii_case("uri") {
            return None;
        }
        let url = e_vcard_attribute_get_value(attribute);
        if url.is_null() {
            return None;
        }
        let is_local = CStr::from_ptr(url)
            .to_bytes()
            .starts_with(LOCAL_PREFIX.as_bytes());
        let path = if is_local {
            g_filename_from_uri(url, ptr::null_mut(), ptr::null_mut())
        } else {
            ptr::null_mut()
        };
        g_free(url.cast());
        let file = (!path.is_null())
            .then(|| PathBuf::from(OsStr::from_bytes(CStr::from_ptr(path).to_bytes())));
        g_free(path.cast());
        is_local.then_some(file)
    }
}

fn is_readable_file(path: &Path) -> bool {
    std::fs::File::open(path)
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}
