// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The rows of the changed occurrences after an offline move of their series.
//!
//! These rows keep the time from before the move. The upload gives them the new time, because it
//! knows the event on the server. For a series that no server has, this module does it at the move.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_OFFLINE_STATE_LOCALLY_CREATED, ECalCache, ECalComponent, ECalMetaBackend, ICalComponent,
    ICalTime, e_cal_backend_notify_component_created, e_cal_cache_get_offline_state,
    e_cal_component_clone, e_cal_component_get_icalcomponent, e_cal_component_new_from_string,
    e_cal_meta_backend_ref_cache, i_cal_component_as_ical_string, i_cal_component_get_uid,
    i_cal_time_clone,
};
use glib_sys::{GError, gchar};
use jmap_backend_core::editions::Saved;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::lock;
use jmap_cal_sync::edit_base;

use crate::backend::{base_of, component_extra, instance, parsed_event, rows_text};
use crate::missing_files::{self, Rows};
use crate::old_zones::all_or_nothing;
use crate::split::{notify_removed, remove_row, series_in};
use crate::{files, moved_base, occurrence, ops};

/// The time that each changed occurrence of a series has after the offline moves of the series.
pub(crate) struct MovedDays(HashMap<String, Owned<ICalTime>>);

impl MovedDays {
    /// # Safety
    ///
    /// `backend` and `cache` must be live.
    pub(crate) unsafe fn of(
        backend: *mut ECalMetaBackend,
        cache: *mut ECalCache,
        rows: &Rows,
    ) -> Self {
        // SAFETY: the contract of this function.
        Self(unsafe { Self::times(backend, cache, rows) }.unwrap_or_default())
    }

    /// The time of each occurrence in `rows` that moved, if the server has a version of the series.
    ///
    /// # Safety
    ///
    /// As for [`MovedDays::of`].
    unsafe fn times(
        backend: *mut ECalMetaBackend,
        cache: *mut ECalCache,
        rows: &Rows,
    ) -> Option<HashMap<String, Owned<ICalTime>>> {
        // SAFETY: the contract of this function. `rows` has live events.
        unsafe {
            let series = series_in(rows)?;
            let uid = read_string(i_cal_component_get_uid(series))?;
            let was = base_of(backend, &uid, &rows_text(backend, &uid)?)?;
            let changed = rows.events().filter_map(|row| {
                let id = files::occurrence_of(row)?;
                Some((id, text_of(row)?))
            });
            let (ids, texts): (Vec<_>, Vec<_>) = changed.unzip();
            let moved = jmap_cal_sync::occurrences_at_new_time(&texts, &text_of(series)?, &was);
            let times = ids.into_iter().zip(moved).filter_map(|(id, text)| {
                let event = parsed_event(CString::new(text?).ok()?.as_ptr())?;
                Some((id, occurrence::time_of(cache, event.as_ptr())?))
            });
            Some(times.collect())
        }
    }

    /// The time of the changed occurrence `row` in its series.
    ///
    /// # Safety
    ///
    /// `cache` and `row` must be live.
    pub(crate) unsafe fn time_of(
        &self,
        cache: *mut ECalCache,
        row: *mut ICalComponent,
    ) -> Option<Owned<ICalTime>> {
        // SAFETY: the contract of this function.
        unsafe {
            let id = files::occurrence_of(row)?;
            match self.0.get(&id) {
                Some(time) => Owned::from_raw(i_cal_time_clone(time.as_ptr())),
                None => occurrence::time_of(cache, row),
            }
        }
    }
}

/// The text of a series that no server has, and its changed occurrences, at the new time.
pub(crate) struct NewRows {
    text: Option<CString>,
    uid: CString,
    /// Each changed row, before and after the move.
    rows: Vec<[Owned<ECalComponent>; 2]>,
}

impl NewRows {
    /// The moved rows of the series `edited`. `None` if the server has the series.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `edited` a valid string.
    pub(crate) unsafe fn of(backend: *mut ECalMetaBackend, edited: *const gchar) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each object, and `rows` keeps its
        // components alive.
        unsafe {
            let uid = read_string(i_cal_component_get_uid(parsed_event(edited)?.as_ptr()))?;
            let uid = cstring_lossy(&uid);
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
            is_new(backend, cache.as_ptr(), &uid, edited).then_some(())?;
            let rows = Rows::of(cache.as_ptr(), &uid);
            let was = text_of(series_in(&rows)?)?;
            let edited = CStr::from_ptr(edited).to_string_lossy();
            let changed = rows.components().filter_map(|row| {
                let event = e_cal_component_get_icalcomponent(row);
                files::occurrence_of(event)?;
                Some((row, text_of(event)?))
            });
            let (changed, texts): (Vec<_>, Vec<_>) = changed.unzip();
            let moved = jmap_cal_sync::occurrences_at_new_time(&texts, &edited, &was);
            let moved = changed.into_iter().zip(moved).filter_map(|(row, text)| {
                let text = CString::new(text?).ok()?;
                let new = Owned::from_raw(e_cal_component_new_from_string(text.as_ptr()))?;
                Some([Owned::from_raw(e_cal_component_clone(row))?, new])
            });
            let rows: Vec<_> = moved.collect();
            let text = jmap_cal_sync::series_at_new_time(&edited, &was);
            let text = text.and_then(|text| CString::new(text).ok());
            Some(Self { text, uid, rows })
        }
    }

    /// The series with its days at the new time, or `None` for "no change".
    pub(crate) fn text(&self) -> Option<&CStr> {
        self.text.as_deref()
    }

    /// Stores the rows at the new time. `false` means that the cache keeps all rows as they were.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `error` a valid, currently-NULL `GError **`.
    pub(crate) unsafe fn store(
        &self,
        backend: *mut ECalMetaBackend,
        error: *mut *mut GError,
    ) -> bool {
        // SAFETY: the contract of this function.
        unsafe { self.replace(backend, |[old, new]| [old, new], error) }
    }

    /// Stores the rows from before the move again.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance.
    pub(crate) unsafe fn put_back(&self, backend: *mut ECalMetaBackend) {
        // SAFETY: the contract of this function.
        unsafe { self.replace(backend, |[old, new]| [new, old], ptr::null_mut()) };
    }

    /// Replaces the first row of each pair that `order` gives with the second one, or no row.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `error` NULL or a valid, currently-NULL `GError **`.
    unsafe fn replace(
        &self,
        backend: *mut ECalMetaBackend,
        order: fn(&[Owned<ECalComponent>; 2]) -> [&Owned<ECalComponent>; 2],
        error: *mut *mut GError,
    ) -> bool {
        if self.rows.is_empty() {
            return true;
        }
        let rows = || self.rows.iter().map(order);
        // SAFETY: the contract of this function. `rows` keeps the components alive.
        unsafe {
            let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
                return false;
            };
            let extra = component_extra(cache.as_ptr(), &self.uid.to_string_lossy());
            let extra = extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr());
            // The new id of a day can be the old id of another one.
            let is_stored = all_or_nothing(cache.as_ptr(), || {
                let cache = cache.as_ptr();
                rows().all(|[from, _]| remove_row(cache, &self.uid, from.as_ptr(), error))
                    && rows().all(|[_, to]| {
                        missing_files::put_waiting_row(cache, &self.uid, to.as_ptr(), extra, error)
                    })
            });
            if !is_stored {
                tracing::warn!("could not store the occurrences at the new time of their series");
                return false;
            }
            // A view can wait for the lock of the cache, so the signals come after the change.
            for [from, _] in rows() {
                notify_removed(backend, from.as_ptr());
            }
            for [_, to] in rows() {
                e_cal_backend_notify_component_created(backend.cast(), to.as_ptr());
            }
            true
        }
    }
}

/// The occurrence `edited` at the time that its series has now, or `None` for "no change".
///
/// The user or another client can have moved the series since the editor opened. EDS finds the
/// row of an occurrence by its time, so the old time makes a second row. With `has_zones`, the
/// result also has a new time zone.
///
/// # Safety
///
/// `backend` must be a live instance, and `edited` a valid string.
pub(crate) unsafe fn day_after_moves(
    backend: *mut ECalMetaBackend,
    edited: *const gchar,
    has_zones: bool,
) -> Option<CString> {
    // SAFETY: the contract of this function. `rows` keeps its events alive.
    unsafe {
        let event = parsed_event(edited)?;
        files::occurrence_of(event.as_ptr())?;
        let row = read_string(i_cal_component_get_uid(event.as_ptr()))?;
        let uid = cstring_lossy(&row);
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        let rows = Rows::of(cache.as_ptr(), &uid);
        let rows: Vec<_> = rows.events().filter_map(|row| text_of(row)).collect();
        let text = CStr::from_ptr(edited).to_string_lossy();
        let text = if is_new(backend, cache.as_ptr(), &uid, edited) {
            let editions = lock(instance(backend)?.editions()?);
            let name = edit_base::without_property(&text, ops::EDITION).1;
            let earlier = editions.texts_near(name.as_deref(), &row);
            match name {
                Some(_) => {
                    let now = rows.concat();
                    jmap_cal_sync::occurrence_at_time_of(&text, &now, earlier)
                }
                None => jmap_cal_sync::occurrence_after_moves(&text, &rows, earlier),
            }
        } else {
            // The upload moves the days of an offline move, because it knows that version.
            let was = base_of(backend, &row, &text)?;
            let now = base_of(backend, &row, &rows_text(backend, &row)?)?;
            jmap_cal_sync::occurrence_in_later_version(&text, &rows, [&was, &now], has_zones)
        }?;
        tracing::debug!(row, "an editor was open during a move of its series");
        CString::new(text).ok()
    }
}

/// The occurrence `event` at the time that the event `id` has on the server, or `None` for "no
/// change".
///
/// The user can have moved the series between the opening of the editor and the upload.
/// The text `shown` of the editor is an occurrence or its series.
///
/// # Safety
///
/// `backend` must be a live instance, and `event` live.
pub(crate) unsafe fn day_after_upload(
    backend: *mut ECalMetaBackend,
    id: &str,
    shown: &Saved,
    event: &Owned<ICalComponent>,
) -> Option<Owned<ICalComponent>> {
    // SAFETY: the contract of this function.
    unsafe {
        files::occurrence_of(event.as_ptr())?;
        let now = base_of(backend, id, &rows_text(backend, id)?)?;
        let text = text_of(event.as_ptr())?;
        let text = {
            let editions = lock(instance(backend)?.editions()?);
            let earlier = editions.texts_near(Some(shown.name()), shown.row());
            jmap_cal_sync::occurrence_at_time_of(&text, &now, earlier)
        }?;
        parsed_event(cstring_lossy(&text).as_ptr())
    }
}

/// Whether no server has the event `uid`, which `edited` changes.
///
/// If an answer got lost, or if a different calendar has the event, the upload knows it.
///
/// # Safety
///
/// `backend` and `cache` must be live, and `edited` a valid string.
unsafe fn is_new(
    backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    uid: &CStr,
    edited: *const gchar,
) -> bool {
    let none = ptr::null_mut();
    // SAFETY: the contract of this function. NULL means "no error".
    unsafe {
        let state =
            e_cal_cache_get_offline_state(cache, uid.as_ptr(), ptr::null(), none, ptr::null_mut());
        let row = uid.to_string_lossy();
        state == E_OFFLINE_STATE_LOCALLY_CREATED
            && rows_text(backend, &row).is_some_and(|rows| base_of(backend, &row, &rows).is_none())
            && !moved_base::has_sent(CStr::from_ptr(edited))
    }
}

/// The text of `event`.
///
/// # Safety
///
/// `event` must be live.
unsafe fn text_of(event: *mut ICalComponent) -> Option<String> {
    // SAFETY: the contract of this function.
    unsafe { take_string(i_cal_component_as_ical_string(event)) }
}
