// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The local copies of the files of an event.
//!
//! EDS makes the path of a local copy from the `UID` and the file name. When an occurrence
//! goes, EDS deletes the copies that its row names. With one path for the series and the
//! occurrence, the series then has no file, and no save of it works. So this gives each
//! occurrence paths of its own.

use std::ffi::CString;
use std::path::PathBuf;
use std::ptr;

use eds_sys::{
    E_CAL_OBJ_MOD_ONLY_THIS, E_CAL_OBJ_MOD_THIS, E_OFFLINE_STATE_SYNCED, E_OFFLINE_STATE_UNKNOWN,
    ECalBackend, ECalMetaBackend, ECalMetaBackendInfo, ECalObjModType, I_CAL_ATTACH_PROPERTY,
    I_CAL_FILENAME_PARAMETER, I_CAL_VEVENT_COMPONENT, ICalComponent, ICalProperty,
    e_cal_backend_create_cache_filename, e_cal_cache_get_offline_state,
    e_cal_meta_backend_ref_cache, e_cal_meta_backend_store_inline_attachments_sync,
    i_cal_attach_get_is_url, i_cal_attach_get_url, i_cal_attach_new_from_url,
    i_cal_component_as_ical_string, i_cal_component_get_first_property,
    i_cal_component_get_next_property, i_cal_component_get_recurrenceid, i_cal_component_get_uid,
    i_cal_component_isa, i_cal_component_set_uid, i_cal_parameter_new_filename,
    i_cal_property_get_attach, i_cal_property_get_first_parameter, i_cal_property_set_attach,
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

use crate::backend::parsed_event;
use crate::marshal;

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

/// Does [`store`] for the occurrences in the texts of `list`, before EDS does it for all.
///
/// A text whose files cannot be stored stays as it is, and EDS reports the failure.
///
/// # Safety
///
/// `backend` must be live, `list` NULL or a list of `marshal::info_list`, and `cancellable`
/// valid or NULL.
pub(crate) unsafe fn store_of_occurrences(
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
            if !text.contains("\nRECURRENCE-ID") || !text.contains("\nATTACH") {
                continue;
            }
            let Some(component) = Owned::from_raw(marshal::component_from_ical(&text)) else {
                continue;
            };
            let mut error = ptr::null_mut();
            let is_stored = events_of(component.as_ptr())
                .iter()
                .filter(|event| occurrence_of(event.as_ptr()).is_some())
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
unsafe fn events_of(component: *mut ICalComponent) -> Vec<Owned<ICalComponent>> {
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
unsafe fn occurrence_of(event: *mut ICalComponent) -> Option<String> {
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
        let occurrence = occurrence_of(event);
        if let Some(occurrence) = &occurrence {
            let path = cstring_lossy(&occurrence_path_uid(&uid, occurrence));
            i_cal_component_set_uid(event, path.as_ptr());
        }
        let is_stored =
            e_cal_meta_backend_store_inline_attachments_sync(backend, event, cancellable, error);
        if occurrence.is_some() {
            i_cal_component_set_uid(event, cstring_lossy(&uid).as_ptr());
        }
        is_stored != GFALSE
    }
}

/// Own copies of the files that a changed occurrence takes from the row of its series.
pub(crate) struct OwnCopies {
    /// The text of the occurrence, which names the copies.
    pub text: CString,
    copies: Vec<PathBuf>,
}

impl OwnCopies {
    /// Makes the copies for `calobj`. `None` if it is no occurrence, or shares no file.
    ///
    /// Offline, EDS stores the text of the user, which has the paths of the series.
    /// For a `scope` of more than this occurrence, EDS makes a series from the text. Its
    /// files then have paths of their own, because the row of the occurrence can stay.
    ///
    /// # Safety
    ///
    /// `backend` must be live, and `calobj` a valid string or NULL.
    pub unsafe fn of(
        backend: *mut ECalBackend,
        calobj: *const gchar,
        scope: ECalObjModType,
    ) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each object.
        unsafe {
            let event = parsed_event(calobj)?;
            let uid = read_string(i_cal_component_get_uid(event.as_ptr()))?;
            let occurrence = occurrence_of(event.as_ptr())?;
            let is_one = scope == E_CAL_OBJ_MOD_THIS || scope == E_CAL_OBJ_MOD_ONLY_THIS;
            let of_series = path_start(backend, &uid)?;
            let of_occurrence = path_start(backend, &occurrence_path_uid(&uid, &occurrence))?;
            let of_split = path_start(
                backend,
                &occurrence_path_uid(&uid, &format!("f{occurrence}")),
            )?;
            let own = if is_one { &of_occurrence } else { &of_split };
            let folder = own.rfind('/').map(|end| &own[..=end])?;
            let mut copies = Vec::new();
            for (property, path) in local_files(event.as_ptr()) {
                let path = path.to_str().unwrap_or_default();
                // EDS deletes only the files beside its cache.
                let Some(name) = path.strip_prefix(folder) else {
                    continue;
                };
                if path.starts_with(own) {
                    continue;
                }
                // A name with the old start can be too long for the file system.
                let name = [&of_occurrence, &of_series]
                    .into_iter()
                    .find_map(|start| path.strip_prefix(start.as_str()))
                    .unwrap_or(name);
                let Some((copy, uri)) = copy_of(path, own, name) else {
                    continue;
                };
                // Without this parameter, EDS makes the name of the file from its path.
                let property = property.as_ptr();
                let named = i_cal_property_get_first_parameter(property, I_CAL_FILENAME_PARAMETER);
                if Owned::from_raw(named).is_none() {
                    let named = i_cal_parameter_new_filename(cstring_lossy(name).as_ptr());
                    i_cal_property_take_parameter(property, named);
                }
                if let Some(attach) = Owned::from_raw(i_cal_attach_new_from_url(uri.as_ptr())) {
                    i_cal_property_set_attach(property, attach.as_ptr());
                }
                copies.push(copy);
            }
            let text = take_string(i_cal_component_as_ical_string(event.as_ptr()))?;
            (!copies.is_empty()).then(|| Self {
                text: cstring_lossy(&text),
                copies,
            })
        }
    }

    /// Deletes the copies after the save, unless it waits for its upload. Online, the text of
    /// the server with its own files replaces the text of the user.
    ///
    /// # Safety
    ///
    /// `backend` must be live. `uid` is the row that the save changed, or `None` after a failure.
    pub unsafe fn drop_unused(self, backend: *mut ECalMetaBackend, uid: Option<&str>) {
        // SAFETY: the contract of this function. `Owned` frees the cache.
        unsafe {
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend));
            if let (Some(uid), Some(cache)) = (uid, cache) {
                let uid = cstring_lossy(uid);
                let (none, no_error) = (ptr::null_mut(), ptr::null_mut());
                let cache = cache.as_ptr();
                let state =
                    e_cal_cache_get_offline_state(cache, uid.as_ptr(), ptr::null(), none, no_error);
                if state != E_OFFLINE_STATE_SYNCED && state != E_OFFLINE_STATE_UNKNOWN {
                    return;
                }
            }
        }
        for copy in &self.copies {
            let _ = std::fs::remove_file(copy);
        }
    }
}

/// The start of the path of each local file that EDS stores for an event with `uid`.
///
/// # Safety
///
/// `backend` must be live.
unsafe fn path_start(backend: *mut ECalBackend, uid: &str) -> Option<String> {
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

/// Links the file `path` to a free path from `start` and `name`. Gives the path and its URI.
fn copy_of(path: &str, start: &str, name: &str) -> Option<(PathBuf, CString)> {
    let mut copy = PathBuf::from(format!("{start}{name}"));
    let mut count = 0;
    while copy.symlink_metadata().is_ok() {
        count += 1;
        copy = PathBuf::from(format!("{start}{count}-{name}"));
    }
    let made = std::fs::hard_link(path, &copy).or_else(|_| std::fs::copy(path, &copy).map(drop));
    if let Err(error) = made {
        tracing::warn!(%error, "an occurrence shares a local file with its series");
        return None;
    }
    let text = cstring_lossy(copy.to_str()?);
    // SAFETY: a valid absolute path. `take_string` frees the URI.
    let uri = unsafe {
        take_string(g_filename_to_uri(
            text.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
        ))
    }?;
    Some((copy, cstring_lossy(&uri)))
}

/// Each `ATTACH` property of `event` that names a local file, with the path.
///
/// # Safety
///
/// `event` must be live.
unsafe fn local_files(event: *mut ICalComponent) -> Vec<(Owned<ICalProperty>, PathBuf)> {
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
