// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repairs the events that name a local file which is gone.
//!
//! EDS reads the local files of an event before each save. If one is gone, the save fails. For
//! an offline change, EDS then stops the upload and the refresh of the calendar, each time.
//! The server version beside the row has the content of its files, so they can come back.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::ptr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT, E_OFFLINE_STATE_LOCALLY_CREATED,
    E_OFFLINE_STATE_LOCALLY_MODIFIED, ECalCache, ECalCacheOfflineChange, ECalComponent,
    ECalMetaBackend, EOfflineState, I_CAL_ATTACH_PROPERTY, I_CAL_FILENAME_PARAMETER, ICalComponent,
    ICalProperty, e_backend_get_online, e_cache_lock, e_cache_unlock, e_cal_backend_notify_error,
    e_cal_cache_get_component_custom_flags, e_cal_cache_get_components_by_uid,
    e_cal_cache_get_offline_changes, e_cal_cache_get_offline_state,
    e_cal_cache_offline_change_free, e_cal_cache_put_component, e_cal_component_get_icalcomponent,
    e_cal_meta_backend_ref_cache, e_util_free_nullable_object_slist, i_cal_attach_get_data,
    i_cal_attach_get_is_url, i_cal_component_as_ical_string, i_cal_component_get_first_property,
    i_cal_component_get_next_property, i_cal_component_get_uid, i_cal_component_new_from_string,
    i_cal_component_remove_property, i_cal_parameter_get_filename, i_cal_property_get_attach,
    i_cal_property_get_first_parameter,
};
use glib_sys::{GError, GFALSE, GSList, g_slist_free_full, gchar};
use jmap_backend_core::error::{cstring_lossy, message_cstring};
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::owned::Owned;
use jmap_cal_sync::edit_base;

use crate::backend::{component_extra, origin_of_rows, shown_title};
use crate::files::{events_of, local_files, occurrence_of, path_start};
use crate::{marshal, moved_base, ops};

/// A local file that is gone, and that no server version has.
struct Lost {
    property: Owned<ICalProperty>,
    name: String,
}

/// Writes the missing local files of the events in `calobj` again, if a server version has them.
/// Then does the same for the other rows of these events.
///
/// # Safety
///
/// `backend` must be live, and `calobj` a valid string or NULL.
pub(crate) unsafe fn restore(backend: *mut ECalMetaBackend, calobj: *const gchar) {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let Some(events) = events_in(calobj) else {
            return;
        };
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return;
        };
        for event in &events {
            restore_or_warn(backend, cache.as_ptr(), event.as_ptr());
        }
        restore_rows(backend, &uids_of(&events));
    }
}

/// Does [`restore_rows`] for the events in `calobj`.
///
/// # Safety
///
/// As for [`restore`].
pub(crate) unsafe fn restore_rows_of(backend: *mut ECalMetaBackend, calobj: *const gchar) {
    // SAFETY: the contract of this function.
    unsafe {
        if let Some(events) = events_in(calobj) {
            restore_rows(backend, &uids_of(&events));
        }
    }
}

/// Writes the missing local files of the rows of `uids` again, if a server version has them.
///
/// EDS reads the files of a series and of all its occurrences for a save of one of them.
///
/// # Safety
///
/// `backend` must be live.
pub(crate) unsafe fn restore_rows(backend: *mut ECalMetaBackend, uids: &BTreeSet<String>) {
    // SAFETY: the contract of this function. `Owned` frees the cache, and `Rows` its components.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return;
        };
        for uid in uids {
            let rows = Rows::of(cache.as_ptr(), &cstring_lossy(uid));
            for event in rows.events() {
                restore_or_warn(backend, cache.as_ptr(), event);
            }
        }
    }
}

/// The uid of each event in the text `calobj`.
///
/// # Safety
///
/// `calobj` must be a valid string or NULL.
pub(crate) unsafe fn uids_in(calobj: *const gchar) -> BTreeSet<String> {
    // SAFETY: the contract of this function.
    unsafe { events_in(calobj) }.map_or_else(BTreeSet::new, |events| uids_of(&events))
}

/// The events in the text `calobj`.
///
/// # Safety
///
/// `calobj` must be a valid string or NULL.
unsafe fn events_in(calobj: *const gchar) -> Option<Vec<Owned<ICalComponent>>> {
    // SAFETY: the contract of this function. `Owned` frees the component.
    unsafe {
        let text = cstring_lossy(&read_string(calobj)?);
        let component = Owned::from_raw(i_cal_component_new_from_string(text.as_ptr()))?;
        Some(events_of(component.as_ptr()))
    }
}

fn uids_of(events: &[Owned<ICalComponent>]) -> BTreeSet<String> {
    // SAFETY: each event is live, and gives a string of its own.
    let uid = |event: &Owned<_>| unsafe { read_string(i_cal_component_get_uid(event.as_ptr())) };
    events.iter().filter_map(uid).collect()
}

/// Does [`restore_event`]. A save with a file that is still gone fails, and tells the user.
///
/// # Safety
///
/// As for [`restore_event`].
unsafe fn restore_or_warn(
    backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    event: *mut ICalComponent,
) {
    // SAFETY: the contract of this function.
    if let Err(error) = unsafe { restore_event(backend, cache, event) } {
        tracing::warn!(%error, "could not write a missing local file again");
    }
}

/// Repairs the offline changes that cannot upload because a local file is gone. Gives `true` if
/// another refresh can upload them.
///
/// An event goes to the server without a file that nobody has, and the user gets a message.
///
/// # Safety
///
/// `backend` must be live. The caller must hold no lock of the backend.
pub(crate) unsafe fn repair_waiting(backend: *mut ECalMetaBackend) -> bool {
    // SAFETY: the contract of this function. `Owned` frees the cache.
    unsafe {
        // A disk of the user can come back before the upload.
        if e_backend_get_online(backend.cast()) == GFALSE {
            return false;
        }
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return false;
        };
        let cache = cache.as_ptr();
        let mut messages = Vec::new();
        let mut is_repaired = false;
        for uid in waiting_rows(cache) {
            let uid = cstring_lossy(&uid);
            if !Rows::of(cache, &uid)
                .events()
                .any(|event| has_missing(event))
            {
                continue;
            }
            // A save of the user must not change the row between the read and the write.
            e_cache_lock(cache.cast(), E_CACHE_LOCK_WRITE);
            is_repaired |= repair_rows(backend, cache, &uid, &mut messages);
            e_cache_unlock(cache.cast(), E_CACHE_UNLOCK_COMMIT);
        }
        for message in messages {
            e_cal_backend_notify_error(backend.cast(), message.as_ptr());
        }
        is_repaired
    }
}

/// Repairs the rows of the event `uid`. Gives `false` if a row still cannot upload.
///
/// # Safety
///
/// `backend` and its `cache` must be live, and the caller must hold the lock of the cache.
unsafe fn repair_rows(
    backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    uid: &CString,
    messages: &mut Vec<CString>,
) -> bool {
    let none = ptr::null_mut();
    // SAFETY: the contract of this function. `rows` keeps its components alive.
    unsafe {
        let state =
            e_cal_cache_get_offline_state(cache, uid.as_ptr(), ptr::null(), none, ptr::null_mut());
        if !waits(state) {
            return false;
        }
        let extra = component_extra(cache, &uid.to_string_lossy());
        let rows = Rows::of(cache, uid);
        for component in rows.components() {
            let event = e_cal_component_get_icalcomponent(component);
            let lost = match restore_event(backend, cache, event) {
                Ok(lost) => lost,
                Err(error) => {
                    tracing::warn!(%error, "could not write a missing local file again");
                    return false;
                }
            };
            if lost.is_empty() {
                continue;
            }
            let title = shown_title(event, uid.to_string_lossy().into_owned());
            for Lost { property, .. } in &lost {
                i_cal_component_remove_property(event, property.as_ptr());
            }
            let extra = extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr());
            if !put_waiting_row(cache, uid, component, extra, ptr::null_mut()) {
                return false;
            }
            let texts = lost
                .iter()
                .map(|lost| ops::saved_without_file(&title, &lost.name));
            messages.extend(texts.map(|text| message_cstring(&text)));
        }
    }
    true
}

/// Stores the changed `component` of the event `uid`, which waits for its upload.
///
/// # Safety
///
/// `cache` and `component` must be live, `extra` a valid string or NULL, and `error` NULL or a
/// valid, currently-NULL `GError **`.
pub(crate) unsafe fn put_waiting_row(
    cache: *mut ECalCache,
    uid: &CString,
    component: *mut ECalComponent,
    extra: *const gchar,
    error: *mut *mut GError,
) -> bool {
    let none = ptr::null_mut();
    // SAFETY: the contract of this function.
    unsafe {
        let occurrence = occurrence_of(e_cal_component_get_icalcomponent(component));
        let occurrence = occurrence.map(|occurrence| cstring_lossy(&occurrence));
        let occurrence = occurrence.as_ref().map_or(ptr::null(), |one| one.as_ptr());
        let mut flags = 0;
        e_cal_cache_get_component_custom_flags(
            cache,
            uid.as_ptr(),
            occurrence,
            &mut flags,
            none,
            ptr::null_mut(),
        );
        e_cal_cache_put_component(
            cache,
            component,
            extra,
            flags,
            E_CACHE_IS_OFFLINE,
            none,
            error,
        ) != GFALSE
    }
}

/// Writes each missing local file of `event` again, and gives those that no version has.
///
/// # Safety
///
/// `backend`, its `cache` and `event` must be live.
unsafe fn restore_event(
    backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    event: *mut ICalComponent,
) -> std::io::Result<Vec<Lost>> {
    let mut lost = Vec::new();
    // SAFETY: the contract of this function. `Owned` frees each new object.
    unsafe {
        let missing = missing_files(event);
        if missing.is_empty() {
            return Ok(lost);
        }
        let uid = read_string(i_cal_component_get_uid(event)).unwrap_or_default();
        let occurrence = occurrence_of(event);
        let versions = versions_of(backend, cache, &uid, event);
        let folder = path_start(backend.cast(), &uid);
        let folder = folder
            .as_deref()
            .and_then(|start| Path::new(start).parent()?.parent());
        for (property, path) in missing {
            let name = file_name(property.as_ptr());
            let of_file = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            let name = name.or(of_file).unwrap_or_default();
            // The text can come from another person, so write only to the folders of the calendars.
            let has_dots = path.components().any(|part| part == Component::ParentDir);
            let is_cached =
                !has_dots && folder.is_some() && path.parent().and_then(Path::parent) == folder;
            let content = versions
                .iter()
                .filter(|_| is_cached)
                .find_map(|version| content_of(version, occurrence.as_deref(), &name));
            let Some(content) = content else {
                lost.push(Lost { property, name });
                continue;
            };
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            std::fs::write(&path, content)?;
            tracing::debug!(uid, "wrote a missing local file again");
        }
    }
    Ok(lost)
}

/// The server versions of the event `uid`, the most recent first. A moved event has the version
/// from its earlier calendar in its text.
///
/// # Safety
///
/// As for [`restore_event`].
unsafe fn versions_of(
    backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    uid: &str,
    event: *mut ICalComponent,
) -> Vec<String> {
    // SAFETY: the contract of this function. `take_string` frees the text.
    let (extra, given) = unsafe {
        let text = take_string(i_cal_component_as_ical_string(event)).unwrap_or_default();
        let given = edit_base::without_property(&text, ops::GIVEN_BASE).1;
        let given = given
            .zip(origin_of_rows(backend))
            .and_then(|(given, here)| moved_base::decoded(&given, &here));
        (component_extra(cache, uid), given)
    };
    let extra = extra.map(|extra| extra.to_string_lossy().into_owned());
    let extras = extra.into_iter().chain(given);
    extras
        .flat_map(|extra| edit_base::versions_of(&extra))
        .collect()
}

/// The content of the file `name` in `version`. An occurrence can have the files of its series.
fn content_of(version: &str, occurrence: Option<&str>, name: &str) -> Option<Vec<u8>> {
    // SAFETY: a new component that `Owned` frees. `events_of` holds each event.
    unsafe {
        let component = Owned::from_raw(marshal::component_from_ical(version))?;
        let events = events_of(component.as_ptr());
        let find = |wanted: Option<&str>| {
            let mut events = events.iter();
            let event = events.find(|one| occurrence_of(one.as_ptr()).as_deref() == wanted)?;
            content_in(event.as_ptr(), name)
        };
        find(occurrence).or_else(|| find(None))
    }
}

/// The content of the file `name` in the text of `event`.
///
/// # Safety
///
/// `event` must be live.
unsafe fn content_in(event: *mut ICalComponent, name: &str) -> Option<Vec<u8>> {
    // SAFETY: the contract of this function. `Owned` takes each new object.
    unsafe {
        let mut property = i_cal_component_get_first_property(event, I_CAL_ATTACH_PROPERTY);
        while let Some(owned) = Owned::from_raw(property) {
            let attach = Owned::from_raw(i_cal_property_get_attach(owned.as_ptr()))?;
            if i_cal_attach_get_is_url(attach.as_ptr()) == GFALSE
                && file_name(owned.as_ptr()).as_deref() == Some(name)
            {
                let data = read_string(i_cal_attach_get_data(attach.as_ptr()))?;
                return STANDARD.decode(data).ok();
            }
            property = i_cal_component_get_next_property(event, I_CAL_ATTACH_PROPERTY);
        }
    }
    None
}

/// The `FILENAME` of the `ATTACH` property `property`. The title of a link can be different.
///
/// # Safety
///
/// `property` must be live.
unsafe fn file_name(property: *mut ICalProperty) -> Option<String> {
    // SAFETY: the contract of this function. `Owned` takes the new parameter.
    unsafe {
        let name = i_cal_property_get_first_parameter(property, I_CAL_FILENAME_PARAMETER);
        let name = Owned::from_raw(name)?;
        read_string(i_cal_parameter_get_filename(name.as_ptr()))
    }
}

/// The local files of `event` that are gone, with their properties.
///
/// # Safety
///
/// `event` must be live.
unsafe fn missing_files(event: *mut ICalComponent) -> Vec<(Owned<ICalProperty>, PathBuf)> {
    // SAFETY: the contract of this function.
    let mut files = unsafe { local_files(event) };
    files.retain(|(_, path)| {
        let read = path.metadata();
        read.is_err_and(|error| error.kind() == ErrorKind::NotFound)
    });
    files
}

/// Whether a local file of `event` is gone.
///
/// # Safety
///
/// `event` must be live.
unsafe fn has_missing(event: *mut ICalComponent) -> bool {
    // SAFETY: the contract of this function.
    unsafe { !missing_files(event).is_empty() }
}

/// Whether a row with this state has a text that waits for its upload.
pub(crate) fn waits(state: EOfflineState) -> bool {
    state == E_OFFLINE_STATE_LOCALLY_CREATED || state == E_OFFLINE_STATE_LOCALLY_MODIFIED
}

/// The uids of the events whose text waits for its upload.
///
/// # Safety
///
/// `cache` must be live.
unsafe fn waiting_rows(cache: *mut ECalCache) -> BTreeSet<String> {
    // SAFETY: the contract of this function. The list is freed with its changes.
    unsafe {
        let changes = e_cal_cache_get_offline_changes(cache, ptr::null_mut(), ptr::null_mut());
        let uids = std::iter::successors(changes.as_ref(), |link| link.next.as_ref())
            .filter_map(|link| link.data.cast::<ECalCacheOfflineChange>().as_ref())
            .filter(|change| waits(change.state))
            .filter_map(|change| read_string(change.uid))
            .collect();
        g_slist_free_full(changes, Some(e_cal_cache_offline_change_free));
        uids
    }
}

/// The components of one event in the cache.
pub(crate) struct Rows(*mut GSList);

impl Rows {
    /// # Safety
    ///
    /// `cache` must be live.
    pub(crate) unsafe fn of(cache: *mut ECalCache, uid: &CString) -> Self {
        let mut rows = ptr::null_mut();
        let none = ptr::null_mut();
        // SAFETY: the contract of this function, and a valid string and out pointer.
        unsafe {
            e_cal_cache_get_components_by_uid(
                cache,
                uid.as_ptr(),
                &mut rows,
                none,
                ptr::null_mut(),
            );
        }
        Self(rows)
    }

    pub(crate) fn components(&self) -> impl Iterator<Item = *mut ECalComponent> {
        // SAFETY: this value owns the list and its live components.
        let first = unsafe { self.0.as_ref() };
        // SAFETY: as above.
        std::iter::successors(first, |link| unsafe { link.next.as_ref() })
            .map(|link| link.data.cast())
    }

    pub(crate) fn events(&self) -> impl Iterator<Item = *mut ICalComponent> {
        // SAFETY: `components` gives live components.
        self.components()
            .map(|component| unsafe { e_cal_component_get_icalcomponent(component) })
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        // SAFETY: this value owns the list and its components.
        unsafe { e_util_free_nullable_object_slist(self.0) };
    }
}
