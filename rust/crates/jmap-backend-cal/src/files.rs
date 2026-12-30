// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The local copies of the files of an event.
//!
//! EDS makes the path of a local copy from the `UID` and the file name. When an occurrence
//! goes, EDS deletes the copies that its row names. With one path for the series and the
//! occurrence, the series then has no file, and no save of it works. The same applies to a copy
//! and its original. So this gives each occurrence and each event paths of its own.
//!
//! Evolution copies a new file to `<UID>-<name>` before the save, over a file that is there. So
//! no other file can stay at such a path: the server would get the new content for both.

use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use eds_sys::{
    E_CACHE_INCLUDE_DELETED, E_CAL_OBJ_MOD_ONLY_THIS, E_CAL_OBJ_MOD_THIS, E_OFFLINE_STATE_SYNCED,
    E_OFFLINE_STATE_UNKNOWN, ECalBackend, ECalCache, ECalMetaBackend, ECalMetaBackendInfo,
    ECalObjModType, I_CAL_ATTACH_PROPERTY, I_CAL_ENCODING_PARAMETER, I_CAL_FILENAME_PARAMETER,
    I_CAL_VALUE_PARAMETER, I_CAL_VEVENT_COMPONENT, ICalComponent, ICalProperty,
    e_cal_backend_create_cache_filename, e_cal_cache_contains, e_cal_cache_get_components_by_uid,
    e_cal_cache_get_offline_state, e_cal_component_get_icalcomponent, e_cal_meta_backend_ref_cache,
    e_cal_meta_backend_store_inline_attachments_sync, e_util_free_nullable_object_slist,
    i_cal_attach_get_data, i_cal_attach_get_is_url, i_cal_attach_get_url,
    i_cal_attach_new_from_url, i_cal_component_as_ical_string, i_cal_component_get_first_property,
    i_cal_component_get_next_property, i_cal_component_get_recurrenceid, i_cal_component_get_uid,
    i_cal_component_isa, i_cal_component_new_from_string, i_cal_component_remove_property,
    i_cal_component_set_uid, i_cal_parameter_get_filename, i_cal_parameter_new_filename,
    i_cal_property_get_attach, i_cal_property_get_first_parameter,
    i_cal_property_remove_parameter_by_kind, i_cal_property_set_attach,
    i_cal_property_take_parameter, i_cal_time_as_ical_string, i_cal_time_is_null_time,
};
use gio_sys::GCancellable;
use glib_sys::{
    GError, GFALSE, GSList, g_clear_error, g_filename_from_uri, g_filename_to_uri, g_free, gchar,
};
use gobject_sys::g_object_ref;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{dup_string, read_string, take_string};
use jmap_backend_core::owned::Owned;
use jmap_cal_sync::occurrence_path_uid;

use crate::marshal;

/// The local name of a file with no name.
const DEFAULT_FILENAME: &str = "attachment.dat";

/// The part after the `UID` in the path of a file that is not of one occurrence.
const OF_EVENT: &str = "jmap";

/// Writes the files in the events of `component` to the cache folder of `backend`, and
/// points each event to its copies. Gives `false` and sets `error` on a failure.
///
/// # Safety
///
/// `backend` and `component` must be live, `cancellable` valid or NULL, and `error` NULL or
/// valid for one write.
pub(crate) unsafe fn store(
    backend: *mut ECalMetaBackend,
    component: *mut ICalComponent,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> bool {
    // SAFETY: the contract of this function. `events_of` holds each event.
    unsafe {
        events_of(component)
            .iter()
            .all(|event| store_of_event(backend, event.as_ptr(), cancellable, error))
    }
}

/// Does [`store`] for the events in the texts of `list`, before EDS does it with its own paths.
///
/// A text whose files cannot be stored stays as it is, and EDS reports the failure.
///
/// # Safety
///
/// `backend` must be live, `list` NULL or a list of `marshal::info_list`, and `cancellable`
/// valid or NULL.
pub(crate) unsafe fn store_in_list(
    backend: *mut ECalMetaBackend,
    list: *mut GSList,
    cancellable: *mut GCancellable,
) {
    let mut link = list;
    // SAFETY: the contract of this function. The new text replaces the old one, which is freed.
    unsafe {
        while let Some(node) = link.as_ref() {
            link = node.next;
            let Some(info) = node.data.cast::<ECalMetaBackendInfo>().as_mut() else {
                continue;
            };
            let text = read_string(info.object).unwrap_or_default();
            if !text.contains("\nATTACH") {
                continue;
            }
            let Some(component) = Owned::from_raw(marshal::component_from_ical(&text)) else {
                continue;
            };
            let mut error = ptr::null_mut();
            let is_stored = events_of(component.as_ptr())
                .iter()
                .all(|event| store_of_event(backend, event.as_ptr(), cancellable, &mut error));
            g_clear_error(&mut error);
            let stored = take_string(i_cal_component_as_ical_string(component.as_ptr()));
            if let Some(stored) = stored.filter(|_| is_stored) {
                g_free(info.object.cast());
                info.object = dup_string(&stored);
            }
        }
    }
}

/// The events in `component`, or `component` itself if it is an event.
///
/// # Safety
///
/// `component` must be live.
pub(crate) unsafe fn events_of(component: *mut ICalComponent) -> Vec<Owned<ICalComponent>> {
    // SAFETY: the contract of this function. `Owned` takes a new reference.
    unsafe {
        if i_cal_component_isa(component) == I_CAL_VEVENT_COMPONENT {
            return Owned::from_raw(g_object_ref(component.cast()).cast())
                .into_iter()
                .collect();
        }
        marshal::child_components(component, I_CAL_VEVENT_COMPONENT)
    }
}

/// The `RECURRENCE-ID` of `event`.
///
/// # Safety
///
/// `event` must be live.
pub(crate) unsafe fn occurrence_of(event: *mut ICalComponent) -> Option<String> {
    // SAFETY: the contract of this function. `Owned` and `take_string` free the new objects.
    unsafe {
        let time = Owned::from_raw(i_cal_component_get_recurrenceid(event))?;
        if i_cal_time_is_null_time(time.as_ptr()) != GFALSE {
            return None;
        }
        take_string(i_cal_time_as_ical_string(time.as_ptr()))
    }
}

/// Does [`store`] for one event.
///
/// # Safety
///
/// As for [`store`].
unsafe fn store_of_event(
    backend: *mut ECalMetaBackend,
    event: *mut ICalComponent,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> bool {
    // SAFETY: the contract of this function. The `UID` is copied before it changes.
    unsafe {
        let file = i_cal_component_get_first_property(event, I_CAL_ATTACH_PROPERTY);
        if Owned::from_raw(file).is_none() {
            return true;
        }
        let uid = read_string(i_cal_component_get_uid(event)).unwrap_or_default();
        let own = cstring_lossy(&own_uid(&uid, occurrence_of(event).as_deref(), None));
        i_cal_component_set_uid(event, own.as_ptr());
        let is_stored =
            e_cal_meta_backend_store_inline_attachments_sync(backend, event, cancellable, error);
        i_cal_component_set_uid(event, cstring_lossy(&uid).as_ptr());
        is_stored != GFALSE
    }
}

/// Own copies of the local files that an event takes from another event, and of its new files.
///
/// A changed occurrence has the text of its series, and a copied or moved event the text of its
/// original. When the other event goes, EDS deletes the files that its row names.
pub(crate) struct OwnCopies {
    /// The text of the event, which names the copies.
    pub text: CString,
    copies: Vec<PathBuf>,
    /// The new files that Evolution wrote, with the `UID` in their paths.
    given: Vec<(String, PathBuf)>,
}

impl OwnCopies {
    /// Makes the copies for the events in `calobj`. `None` if they share no file.
    ///
    /// Offline, EDS stores the text of the user, which has the paths of the other event.
    /// `scope` is `None` for a new event.
    ///
    /// # Safety
    ///
    /// `backend` must be live, and `calobj` a valid string or NULL.
    pub unsafe fn of(
        backend: *mut ECalBackend,
        calobj: *const gchar,
        scope: Option<ECalObjModType>,
    ) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each object.
        unsafe {
            let text = read_string(calobj).filter(|text| text.contains("\nATTACH"))?;
            let text = cstring_lossy(&text);
            let component = Owned::from_raw(i_cal_component_new_from_string(text.as_ptr()))?;
            let mut copies = Vec::new();
            let mut given = Vec::new();
            for event in events_of(component.as_ptr()) {
                own_copies_of_event(backend, event.as_ptr(), scope, &mut copies, &mut given);
                own_paths_of_new_files(backend, event.as_ptr(), scope, &mut copies);
            }
            let text = take_string(i_cal_component_as_ical_string(component.as_ptr()))?;
            (!copies.is_empty()).then(|| Self {
                text: cstring_lossy(&text),
                copies,
                given,
            })
        }
    }

    /// Deletes the copies that no row of `uids` names, unless a row waits for its upload.
    /// Online, the text of the server with its own files replaces the text of the user.
    ///
    /// After a save, the files that Evolution wrote go too. After a failure, the open editor
    /// still names them.
    ///
    /// # Safety
    ///
    /// `backend` must be live. `uids` has the rows that the save changed, or none after a failure.
    pub unsafe fn drop_unused(self, backend: *mut ECalMetaBackend, uids: &[String]) {
        let mut rows: BTreeSet<&String> = uids.iter().collect();
        if !uids.is_empty() {
            rows.extend(self.given.iter().map(|(uid, _)| uid));
        }
        let mut named = Vec::new();
        let mut waits = false;
        // SAFETY: the contract of this function. `Owned` frees the cache.
        unsafe {
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend));
            for uid in rows {
                let Some(cache) = &cache else { return };
                let uid = cstring_lossy(uid);
                // The second part of a split series is not in `uids`, but it waits too.
                let (none, no_error) = (ptr::null_mut(), ptr::null_mut());
                let state = e_cal_cache_get_offline_state(
                    cache.as_ptr(),
                    uid.as_ptr(),
                    ptr::null(),
                    none,
                    no_error,
                );
                waits |= state != E_OFFLINE_STATE_SYNCED && state != E_OFFLINE_STATE_UNKNOWN;
                match files_of_rows(cache.as_ptr(), &uid) {
                    Some(files) => named.extend(files),
                    // It is not known which files this row names.
                    None => return,
                }
            }
        }
        let copies = self.copies.iter().filter(|_| !waits);
        let given = self.given.iter().map(|(_, path)| path);
        let given = given.filter(|_| !uids.is_empty());
        for file in copies.chain(given).filter(|file| !named.contains(file)) {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// The local files that the rows of the event `uid` name. `None` if the rows cannot be read.
///
/// # Safety
///
/// `cache` must be live.
unsafe fn files_of_rows(cache: *mut ECalCache, uid: &CStr) -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    let (none, no_error) = (ptr::null_mut(), ptr::null_mut());
    let mut rows = ptr::null_mut();
    let uid = uid.as_ptr();
    // SAFETY: the contract of this function. The list is freed with its components.
    unsafe {
        if e_cal_cache_get_components_by_uid(cache, uid, &mut rows, none, no_error) == GFALSE {
            let is_there =
                e_cal_cache_contains(cache, uid, ptr::null(), E_CACHE_INCLUDE_DELETED) != GFALSE;
            return (!is_there).then_some(files);
        }
        let mut link = rows;
        while let Some(node) = link.as_ref() {
            let event = e_cal_component_get_icalcomponent(node.data.cast());
            files.extend(local_files(event).into_iter().map(|(_, path)| path));
            link = node.next;
        }
        e_util_free_nullable_object_slist(rows);
    }
    Some(files)
}

/// Points `event` to own copies of the files in the folder of a calendar that are not its own.
/// Adds the paths to `copies`, and to `given` each path from the `UID` of the event.
///
/// # Safety
///
/// `backend` and `event` must be live.
unsafe fn own_copies_of_event(
    backend: *mut ECalBackend,
    event: *mut ICalComponent,
    scope: Option<ECalObjModType>,
    copies: &mut Vec<PathBuf>,
    given: &mut Vec<(String, PathBuf)>,
) {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let files = local_files(event);
        let uid = read_string(i_cal_component_get_uid(event)).filter(|_| !files.is_empty());
        let Some(uid) = uid else { return };
        let occurrence = occurrence_of(event);
        let own = own_uid(&uid, occurrence.as_deref(), scope);
        let (Some(own), Some(start)) = (path_start(backend, &own), path_start(backend, &uid))
        else {
            return;
        };
        let folder = Path::new(&own).parent();
        let of_occurrence = occurrence
            .as_deref()
            .map(|one| own_uid(&uid, Some(one), None));
        let of_event = own_uid(&uid, None, None);
        let starts = of_occurrence.iter().chain([&of_event, &uid]);
        let starts: Vec<_> = starts.filter_map(|uid| path_start(backend, uid)).collect();
        for (property, path) in files {
            let of_file = path.parent();
            let is_cached = of_file.and_then(Path::parent) == folder.and_then(Path::parent);
            let name = path.file_name().and_then(|name| name.to_str());
            let (Some(name), Some(text)) = (name, path.to_str()) else {
                continue;
            };
            // An event that only changes keeps its files, but not at the path of Evolution.
            let is_given = of_file == folder && text.starts_with(&start);
            let stays = scope.is_some() && occurrence.is_none() && of_file == folder && !is_given;
            if !is_cached || stays || text.starts_with(&own) {
                continue;
            }
            // The original can be in the folder of a different calendar.
            let last = |start: &String| Some(Path::new(start).file_name()?.to_str()?.to_owned());
            let old = starts.iter().filter_map(last);
            let name = old
                .into_iter()
                .find_map(|old| name.strip_prefix(&old))
                .unwrap_or(name);
            let Some((copy, uri)) = copy_of(&path, &own, name) else {
                continue;
            };
            point_to(property.as_ptr(), name, &uri);
            copies.push(copy);
            if is_given {
                given.push((uid.clone(), path));
            }
        }
    }
}

/// The name in place of the `UID` in the paths of the own files of an event.
///
/// For a `scope` of more than one occurrence, EDS makes a series from the text of an occurrence.
/// Its files then have paths of their own, because the row of the occurrence can stay.
fn own_uid(uid: &str, occurrence: Option<&str>, scope: Option<ECalObjModType>) -> String {
    let is_one = |scope| scope == E_CAL_OBJ_MOD_THIS || scope == E_CAL_OBJ_MOD_ONLY_THIS;
    match occurrence {
        Some(one) if !scope.is_none_or(is_one) => occurrence_path_uid(uid, &format!("f{one}")),
        Some(one) => occurrence_path_uid(uid, one),
        None => occurrence_path_uid(uid, OF_EVENT),
    }
}

/// Points the `ATTACH` property `property` to `uri`. A file with no name gets `name`.
///
/// # Safety
///
/// `property` must be live.
unsafe fn point_to(property: *mut ICalProperty, name: &str, uri: &CStr) {
    // SAFETY: the contract of this function. The property takes the new parameter.
    unsafe {
        // Without this parameter, EDS makes the name of the file from its path.
        let named = i_cal_property_get_first_parameter(property, I_CAL_FILENAME_PARAMETER);
        if Owned::from_raw(named).is_none() {
            let named = i_cal_parameter_new_filename(cstring_lossy(name).as_ptr());
            i_cal_property_take_parameter(property, named);
        }
        if let Some(attach) = Owned::from_raw(i_cal_attach_new_from_url(uri.as_ptr())) {
            i_cal_property_set_attach(property, attach.as_ptr());
        }
    }
}

/// Writes the new files in the text of `event` to own paths, and points `event` to them. Adds
/// these paths to `copies`.
///
/// EDS makes the path from the `UID` and the file name only, so two files of one name would get
/// the content of the last one.
///
/// # Safety
///
/// `backend` and `event` must be live.
unsafe fn own_paths_of_new_files(
    backend: *mut ECalBackend,
    event: *mut ICalComponent,
    scope: Option<ECalObjModType>,
    copies: &mut Vec<PathBuf>,
) {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let files = new_files(event);
        let uid = read_string(i_cal_component_get_uid(event)).filter(|_| !files.is_empty());
        let Some(uid) = uid else { return };
        let own = own_uid(&uid, occurrence_of(event).as_deref(), scope);
        for (property, content) in files {
            let name = file_name(&property);
            let name = name.as_deref().unwrap_or(DEFAULT_FILENAME);
            let start = path_start(backend, &own);
            let Some((start, path)) = start.zip(path_of(backend, &own, name)) else {
                continue;
            };
            // The name can come from another person and have a slash, so EDS makes it safe.
            let Some(safe_name) = path.to_str().and_then(|path| path.strip_prefix(&start)) else {
                continue;
            };
            let free = free_path(&start, safe_name);
            let Some(uri) = uri_of(&free) else { continue };
            if let Err(error) = std::fs::write(&free, content) {
                tracing::warn!(%error, "a new file has no local path of its own");
                continue;
            }
            for kind in [I_CAL_VALUE_PARAMETER, I_CAL_ENCODING_PARAMETER] {
                i_cal_property_remove_parameter_by_kind(property.as_ptr(), kind);
            }
            point_to(property.as_ptr(), name, &uri);
            copies.push(free);
        }
    }
}

/// Points `event` and `before` to the local files in `rows` if EDS deleted their own.
///
/// `event` is the edit from an editor that was open during an upload, and `before` the text that
/// it showed. The upload gave the event a new row, whose texts are `rows`, and EDS deleted the
/// files of the old one. A file that the new row does not have goes from both, so the save does
/// not change it.
///
/// # Safety
///
/// `event` and `before` must be live.
pub(crate) unsafe fn replace_deleted(
    event: &Owned<ICalComponent>,
    before: &Owned<ICalComponent>,
    rows: &[CString],
) {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let gone = |event: &Owned<ICalComponent>| {
            let mut files = local_files(event.as_ptr());
            files.retain(|(_, path)| !path.exists());
            files
        };
        let old = gone(before);
        if old.is_empty() {
            return;
        }
        let occurrence = occurrence_of(event.as_ptr());
        let files_of = |occurrence: &Option<String>| {
            rows.iter().find_map(|row| {
                let row = Owned::from_raw(i_cal_component_new_from_string(row.as_ptr()))?;
                (occurrence_of(row.as_ptr()) == *occurrence).then(|| local_files(row.as_ptr()))
            })
        };
        // An occurrence with no row has the files of its series.
        let current = files_of(&occurrence).or_else(|| files_of(&None));
        let current = current.unwrap_or_default();
        for (event, files) in [(event, gone(event)), (before, gone(before))] {
            for (property, path) in files {
                // The save must fail for a new file that does not exist.
                if !old.iter().any(|(_, old)| *old == path) {
                    continue;
                }
                let name = file_name(&property);
                let same = current
                    .iter()
                    .find(|(other, _)| name.is_some() && file_name(other) == name);
                let same = same.and_then(|(other, _)| {
                    Owned::from_raw(i_cal_property_get_attach(other.as_ptr()))
                });
                if let Some(attach) = same {
                    i_cal_property_set_attach(property.as_ptr(), attach.as_ptr());
                } else {
                    i_cal_component_remove_property(event.as_ptr(), property.as_ptr());
                }
            }
        }
    }
}

/// The `FILENAME` of the `ATTACH` property `property`.
///
/// # Safety
///
/// `property` must be live.
unsafe fn file_name(property: &Owned<ICalProperty>) -> Option<String> {
    // SAFETY: the contract of this function. `Owned` frees the parameter after its last use.
    unsafe {
        let name = i_cal_property_get_first_parameter(property.as_ptr(), I_CAL_FILENAME_PARAMETER);
        let name = Owned::from_raw(name)?;
        read_string(i_cal_parameter_get_filename(name.as_ptr()))
    }
}

/// The start of the path of each local file that EDS stores for an event with `uid`.
///
/// # Safety
///
/// `backend` must be live.
pub(crate) unsafe fn path_start(backend: *mut ECalBackend, uid: &str) -> Option<String> {
    // SAFETY: the contract of this function, and valid strings. `take_string` frees the path.
    let path = unsafe {
        let uid = cstring_lossy(uid);
        take_string(e_cal_backend_create_cache_filename(
            backend,
            uid.as_ptr(),
            c"x".as_ptr(),
            0,
        ))
    }?;
    path.strip_suffix('x').map(str::to_owned)
}

/// The path that EDS gives the file `name` of an event with `uid`.
///
/// # Safety
///
/// `backend` must be live.
unsafe fn path_of(backend: *mut ECalBackend, uid: &str, name: &str) -> Option<PathBuf> {
    let (uid, name) = (cstring_lossy(uid), cstring_lossy(name));
    if uid.is_empty() || name.is_empty() {
        return None;
    }
    // SAFETY: the contract of this function, and valid strings. `take_string` frees the path.
    unsafe {
        let path = e_cal_backend_create_cache_filename(backend, uid.as_ptr(), name.as_ptr(), 0);
        take_string(path).map(PathBuf::from)
    }
}

/// Copies the file `path` to a free path from `start` and `name`. Gives the path and its URI.
///
/// A hard link is not sufficient: GLib writes a new content into a file with two links.
fn copy_of(path: &Path, start: &str, name: &str) -> Option<(PathBuf, CString)> {
    let copy = free_path(start, name);
    if let Err(error) = std::fs::copy(path, &copy) {
        tracing::warn!(%error, "an event shares a local file with another event");
        return None;
    }
    let uri = uri_of(&copy)?;
    Some((copy, uri))
}

/// A path from `start` and `name` that no file has.
fn free_path(start: &str, name: &str) -> PathBuf {
    // The path of the other event can have a shorter `UID`. A file name has at most 255 bytes.
    let folder = start.rfind('/').map_or(0, |slash| slash + 1);
    let room = 240_usize.saturating_sub(start.len() - folder);
    let mut cut = name.len().saturating_sub(room);
    while !name.is_char_boundary(cut) {
        cut += 1;
    }
    let name = &name[cut..];
    let mut free = PathBuf::from(format!("{start}{name}"));
    let mut count = 0;
    while free.symlink_metadata().is_ok() {
        count += 1;
        free = PathBuf::from(format!("{start}{count}-{name}"));
    }
    free
}

/// The URI of the absolute path `path`.
fn uri_of(path: &Path) -> Option<CString> {
    let text = cstring_lossy(path.to_str()?);
    // SAFETY: a valid absolute path. `take_string` frees the URI.
    let uri = unsafe {
        take_string(g_filename_to_uri(
            text.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
        ))
    }?;
    Some(cstring_lossy(&uri))
}

/// Each `ATTACH` property of `event` that has the content of a file, with this content.
///
/// # Safety
///
/// `event` must be live.
unsafe fn new_files(event: *mut ICalComponent) -> Vec<(Owned<ICalProperty>, Vec<u8>)> {
    let mut files = Vec::new();
    // SAFETY: the contract of this function. `Owned` takes each new object.
    unsafe {
        let mut property = i_cal_component_get_first_property(event, I_CAL_ATTACH_PROPERTY);
        while let Some(owned) = Owned::from_raw(property) {
            let attach = Owned::from_raw(i_cal_property_get_attach(owned.as_ptr()));
            let attach = attach.filter(|one| i_cal_attach_get_is_url(one.as_ptr()) == GFALSE);
            let data = attach.and_then(|one| read_string(i_cal_attach_get_data(one.as_ptr())));
            if let Some(content) = data.and_then(|data| STANDARD.decode(data).ok()) {
                files.push((owned, content));
            }
            property = i_cal_component_get_next_property(event, I_CAL_ATTACH_PROPERTY);
        }
    }
    files
}

/// Each `ATTACH` property of `event` that names a local file, with the path.
///
/// # Safety
///
/// `event` must be live.
pub(crate) unsafe fn local_files(event: *mut ICalComponent) -> Vec<(Owned<ICalProperty>, PathBuf)> {
    let mut files = Vec::new();
    // SAFETY: the contract of this function. `Owned` takes each new object.
    unsafe {
        let mut property = i_cal_component_get_first_property(event, I_CAL_ATTACH_PROPERTY);
        while let Some(owned) = Owned::from_raw(property) {
            if let Some(path) = local_path(owned.as_ptr()) {
                files.push((owned, path));
            }
            property = i_cal_component_get_next_property(event, I_CAL_ATTACH_PROPERTY);
        }
    }
    files
}

/// The path of the local file that the `ATTACH` property `property` names.
///
/// # Safety
///
/// `property` must be live.
unsafe fn local_path(property: *mut ICalProperty) -> Option<PathBuf> {
    // SAFETY: the contract of this function. `Owned` and `take_string` free the new objects.
    unsafe {
        let attach = Owned::from_raw(i_cal_property_get_attach(property))?;
        if i_cal_attach_get_is_url(attach.as_ptr()) == GFALSE {
            return None;
        }
        // libical can give the URL with the escapes of the text (RFC 5545 section 3.3.11).
        let uri = read_string(i_cal_attach_get_url(attach.as_ptr()))?.replace('\\', "");
        let uri = cstring_lossy(&uri);
        let path = g_filename_from_uri(uri.as_ptr(), ptr::null_mut(), ptr::null_mut());
        take_string(path).map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_keeps_its_content_when_the_original_gets_a_new_one() {
        let folder = std::env::temp_dir().join(format!("jmap-files-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let original = folder.join("CE1-one.txt");
        std::fs::write(&original, "old").unwrap();
        let start = folder.join("CE1-jmap-");

        let (copy, uri) = copy_of(&original, start.to_str().unwrap(), "one.txt").unwrap();
        std::fs::write(&original, "new").unwrap();

        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "old");
        assert!(uri.to_str().unwrap().ends_with("/CE1-jmap-one.txt"));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
