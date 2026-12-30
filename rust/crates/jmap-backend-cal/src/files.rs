// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The local copies of the files of an event.
//!
//! EDS makes the path of a local copy from the `UID` and the file name. When an occurrence
//! goes, EDS deletes the copies that its row names. With one path for the series and the
//! occurrence, the series then has no file, and no save of it works. So this gives each
//! occurrence paths of its own.

use std::ptr;

use eds_sys::{
    ECalMetaBackend, ECalMetaBackendInfo, I_CAL_ATTACH_PROPERTY, I_CAL_VEVENT_COMPONENT,
    ICalComponent, e_cal_meta_backend_store_inline_attachments_sync,
    i_cal_component_as_ical_string, i_cal_component_get_first_property,
    i_cal_component_get_recurrenceid, i_cal_component_get_uid, i_cal_component_isa,
    i_cal_component_set_uid, i_cal_time_as_ical_string, i_cal_time_is_null_time,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GSList, g_clear_error, g_free};
use gobject_sys::g_object_ref;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{dup_string, read_string, take_string};
use jmap_backend_core::owned::Owned;
use jmap_cal_sync::occurrence_path_uid;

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
