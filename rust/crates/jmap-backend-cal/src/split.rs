// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The changed occurrences that a series loses when EDS splits it.
//!
//! For a change of an occurrence and all later ones, EDS ends the series before that occurrence
//! and creates a new one from it on. But `ECalMetaBackend` keeps the rows of the changed
//! occurrences after the end, so the calendar shows these days two times. The local calendar
//! of EDS removes them, and this module does the same.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::ptr;

use eds_sys::{
    E_CACHE_IS_ONLINE, E_CAL_OBJ_MOD_THIS_AND_FUTURE, ECalCache, ECalComponent, ECalMetaBackend,
    ECalObjModType, ICalComponent, ICalTime, e_cal_backend_notify_component_removed,
    e_cal_cache_remove_component, e_cal_cache_resolve_timezone_cb,
    e_cal_component_get_icalcomponent, e_cal_component_get_id, e_cal_component_has_recurrences,
    e_cal_component_id_free, e_cal_component_id_get_rid, e_cal_component_new_from_string,
    e_cal_meta_backend_ref_cache, e_cal_recur_ensure_end_dates, i_cal_component_get_uid,
    i_cal_time_compare,
};
use glib_sys::{
    GFALSE, GSList, GTRUE, g_error_free, g_slist_free, g_slist_prepend, g_slist_reverse, gchar,
};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;

use crate::missing_files::Rows;
use crate::{files, occurrence};

/// The end of a series.
struct End {
    uid: String,
    /// The `RECURRENCE-ID` of each row that goes.
    gone: BTreeSet<String>,
}

thread_local! {
    /// The series that EDS splits in this thread.
    static END: RefCell<Option<End>> = const { RefCell::new(None) };
}

/// A split that EDS does in this thread, until the drop.
#[must_use]
pub(crate) struct Split(());

impl Split {
    /// Tells if EDS splits a series for the edit `text`, and starts the split.
    ///
    /// The caller knows that the occurrence is not the first one of its series.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `text` a valid string.
    pub(crate) unsafe fn start(
        backend: *mut ECalMetaBackend,
        text: *const gchar,
        scope: ECalObjModType,
    ) -> Option<Self> {
        if scope != E_CAL_OBJ_MOD_THIS_AND_FUTURE {
            return None;
        }
        // SAFETY: the contract of this function. The component owns its event.
        unsafe {
            let edited = Owned::from_raw(e_cal_component_new_from_string(text))?;
            // EDS changes nothing for a text with no rule.
            if e_cal_component_has_recurrences(edited.as_ptr()) == GFALSE {
                return None;
            }
            let event = e_cal_component_get_icalcomponent(edited.as_ptr());
            let uid = read_string(i_cal_component_get_uid(event))?;
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
            let from = occurrence::time_of(cache.as_ptr(), event)?;
            let rows = Rows::of(cache.as_ptr(), &cstring_lossy(&uid));
            let gone = rows_after(cache.as_ptr(), &rows, &from);
            END.set(Some(End { uid, gone }));
        }
        Some(Self(()))
    }

    /// Removes the rows after the end from the cache, and tells the clients.
    ///
    /// Offline, EDS stored them again. Online, the answer of the server has none of them.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance.
    pub(crate) unsafe fn drop_rows(&self, backend: *mut ECalMetaBackend) {
        let Some(uid) = END.with_borrow(|end| Some(cstring_lossy(&end.as_ref()?.uid))) else {
            return;
        };
        // SAFETY: the contract of this function. This function owns the reference to the cache.
        unsafe {
            let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
                return;
            };
            for row in Rows::of(cache.as_ptr(), &uid).components() {
                if is_after_end(row) {
                    drop_row(backend, cache.as_ptr(), &uid, row);
                }
            }
        }
    }
}

impl Drop for Split {
    fn drop(&mut self) {
        END.set(None);
    }
}

/// A list that does not own its components.
pub(crate) struct Left(*mut GSList);

impl Left {
    pub(crate) fn as_ptr(&self) -> *const GSList {
        self.0
    }
}

impl Drop for Left {
    fn drop(&mut self) {
        // SAFETY: this value owns the list.
        unsafe { g_slist_free(self.0) };
    }
}

/// The components of `instances` that the series still has, or `None` for "all of them".
///
/// # Safety
///
/// `instances` must be NULL or a valid list of components, and must outlive the result.
pub(crate) unsafe fn instances_left(instances: *const GSList) -> Option<Left> {
    // SAFETY: the contract of this function.
    unsafe {
        let links = || std::iter::successors(instances.as_ref(), |link| link.next.as_ref());
        if !links().any(|link| is_after_end(link.data.cast())) {
            return None;
        }
        let left = links().filter(|link| !is_after_end(link.data.cast()));
        let list = left.fold(ptr::null_mut(), |list, link| {
            g_slist_prepend(list, link.data)
        });
        Some(Left(g_slist_reverse(list)))
    }
}

/// Writes the date of the last occurrence into the rule of `series`, if the rule has a `COUNT`.
///
/// EDS does this for a split, but not for a deletion of all later occurrences. The save needs
/// the date to find an occurrence after the end that only another client changed.
///
/// # Safety
///
/// `backend` must be a live instance, and `series` must be live.
pub(crate) unsafe fn write_end_date(backend: *mut ECalMetaBackend, series: *mut ECalComponent) {
    // SAFETY: the contract of this function. This function owns the reference to the cache.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return;
        };
        e_cal_recur_ensure_end_dates(
            series,
            GTRUE,
            Some(e_cal_cache_resolve_timezone_cb),
            cache.as_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
}

/// Whether `component` is an occurrence that its series loses in the split of this thread.
///
/// # Safety
///
/// `component` must be NULL or live.
unsafe fn is_after_end(component: *mut ECalComponent) -> bool {
    END.with_borrow(|end| {
        let Some(end) = end.as_ref().filter(|_| !component.is_null()) else {
            return false;
        };
        // SAFETY: the contract of this function. The component owns its event.
        unsafe {
            let event = e_cal_component_get_icalcomponent(component);
            read_string(i_cal_component_get_uid(event)).as_ref() == Some(&end.uid)
                && files::occurrence_of(event).is_some_and(|id| end.gone.contains(&id))
        }
    })
}

/// The `RECURRENCE-ID` of each occurrence in `rows` that the new series has from `from` on.
///
/// An additional occurrence, which no rule or date of the series gives, stays. The new series does
/// not have it, so its day would be lost.
///
/// # Safety
///
/// `cache` must be live.
unsafe fn rows_after(
    cache: *mut ECalCache,
    rows: &Rows,
    from: &Owned<ICalTime>,
) -> BTreeSet<String> {
    // SAFETY: the contract of this function, and `rows` has live events.
    unsafe {
        let Some(series) = rows
            .events()
            .find(|row| files::occurrence_of(*row).is_none())
        else {
            return BTreeSet::new();
        };
        let goes = |row: &*mut ICalComponent| {
            occurrence::time_of(cache, *row).is_some_and(|time| {
                match i_cal_time_compare(time.as_ptr(), from.as_ptr()) {
                    0 => true,
                    1.. => occurrence::has_occurrence(cache, series, &time),
                    _ => false,
                }
            })
        };
        let rows = rows.events().filter(goes);
        rows.filter_map(|row| files::occurrence_of(row)).collect()
    }
}

/// Removes the row `row` of the series `uid`. The upload of the series tells the server.
///
/// # Safety
///
/// `backend`, `cache` and `row` must be live.
unsafe fn drop_row(
    backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    uid: &CString,
    row: *mut ECalComponent,
) {
    let none = ptr::null_mut();
    let mut failure = ptr::null_mut();
    // SAFETY: the contract of this function. The id and the error are freed here.
    unsafe {
        let id = e_cal_component_get_id(row);
        let rid = e_cal_component_id_get_rid(id);
        e_cal_cache_remove_component(
            cache,
            uid.as_ptr(),
            rid,
            0,
            E_CACHE_IS_ONLINE,
            none,
            &mut failure,
        );
        if failure.is_null() {
            e_cal_backend_notify_component_removed(backend.cast(), id, row, ptr::null_mut());
        } else {
            tracing::warn!("could not drop the row of an occurrence after a split");
            g_error_free(failure);
        }
        e_cal_component_id_free(id.cast());
    }
}
