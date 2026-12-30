// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The changed occurrences that a series loses when EDS splits it.
//!
//! For a change of an occurrence and all later ones, EDS ends the series before that occurrence
//! and creates a new one from it on. But `ECalMetaBackend` keeps the rows of the changed
//! occurrences after the end, so the calendar shows these days two times. The local calendar
//! of EDS removes them, and this module does the same.
//!
//! For a deletion of an occurrence and all later ones, EDS reads some times in a wrong time zone.
//! This module then corrects the rows and the end of the rule.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::ptr::{self, NonNull};

use eds_sys::{
    E_CACHE_EXCLUDE_DELETED, E_CACHE_IS_ONLINE, E_CAL_OBJ_MOD_THIS_AND_FUTURE, ECalCache,
    ECalComponent, ECalComponentId, ECalMetaBackend, ECalObjModType, I_CAL_RRULE_PROPERTY,
    ICalComponent, ICalTime, ICalTimezone, e_cal_backend_notify_component_removed,
    e_cal_cache_contains, e_cal_cache_remove_component, e_cal_cache_resolve_timezone_cb,
    e_cal_component_get_icalcomponent, e_cal_component_get_id, e_cal_component_has_recurrences,
    e_cal_component_id_free, e_cal_component_id_get_rid, e_cal_component_id_get_uid,
    e_cal_component_new_from_string, e_cal_meta_backend_ref_cache, e_cal_recur_ensure_end_dates,
    i_cal_component_as_ical_string, i_cal_component_get_first_property, i_cal_component_get_uid,
    i_cal_component_take_property, i_cal_property_get_rrule, i_cal_property_new_exdate,
    i_cal_property_set_rrule, i_cal_recurrence_get_count, i_cal_recurrence_get_until,
    i_cal_recurrence_set_until, i_cal_time_adjust, i_cal_time_clone, i_cal_time_compare,
    i_cal_time_convert_to_zone, i_cal_time_is_date, i_cal_time_is_null_time, i_cal_time_is_utc,
    i_cal_time_new_from_string, i_cal_time_set_timezone, i_cal_timezone_get_utc_timezone,
};
use glib_sys::{
    GFALSE, GSList, GTRUE, g_error_free, g_slist_free, g_slist_prepend, g_slist_reverse, gchar,
};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::owned::Owned;

use crate::backend::component_extra;
use crate::missing_files::{self, Rows};
use crate::{files, occurrence};

/// The end of a series.
struct End {
    uid: String,
    /// The `RECURRENCE-ID` of each row that goes.
    gone: BTreeSet<String>,
    until: Option<Until>,
}

/// The `UNTIL` for a deletion.
struct Until {
    /// The first deleted occurrence.
    from: Owned<ICalTime>,
    /// EDS before 3.57.3 reads the UTC time in the time zone of the series.
    misread: Option<Owned<ICalTime>>,
    correct: Owned<ICalTime>,
}

impl Until {
    /// # Safety
    ///
    /// `from` must be live, and `zone` valid.
    unsafe fn before(from: Owned<ICalTime>, zone: Option<NonNull<ICalTimezone>>) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each new time.
        unsafe {
            let Some(zone) = zone else {
                let correct = Owned::from_raw(i_cal_time_clone(from.as_ptr()))?;
                let is_date = i_cal_time_is_date(from.as_ptr()) != GFALSE;
                let (days, seconds) = if is_date { (-1, 0) } else { (0, -1) };
                i_cal_time_adjust(correct.as_ptr(), days, 0, 0, seconds);
                return Some(Self {
                    from,
                    misread: None,
                    correct,
                });
            };
            let utc = i_cal_timezone_get_utc_timezone();
            let one_second_before = |time: &Owned<ICalTime>| {
                let end = Owned::from_raw(i_cal_time_convert_to_zone(time.as_ptr(), utc))?;
                i_cal_time_adjust(end.as_ptr(), 0, 0, 0, -1);
                Some(end)
            };
            let misread = Owned::from_raw(i_cal_time_convert_to_zone(from.as_ptr(), utc))?;
            i_cal_time_set_timezone(misread.as_ptr(), zone.as_ptr());
            Some(Self {
                misread: Some(one_second_before(&misread)?),
                correct: one_second_before(&from)?,
                from,
            })
        }
    }
}

thread_local! {
    /// The series that EDS splits in this thread.
    static END: RefCell<Option<End>> = const { RefCell::new(None) };
}

/// A split that EDS does in this thread, until the drop.
#[must_use]
pub(crate) struct Split {
    text: Option<CString>,
}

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
            if let Some(series) = series_in(&rows) {
                occurrence::write_time_before(cache.as_ptr(), series, event, &from);
            }
            let text = take_string(i_cal_component_as_ical_string(event));
            END.set(Some(End {
                uid,
                gone,
                until: None,
            }));
            Some(Self {
                text: text.map(|text| cstring_lossy(&text)),
            })
        }
    }

    /// The edit for EDS, with a time that no occurrence has.
    pub(crate) fn text(&self) -> Option<&CStr> {
        self.text.as_deref()
    }

    /// Starts the deletion of the occurrence in `ids` and all later ones.
    ///
    /// The result is `None` for a different deletion.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `ids` a valid list of ids.
    pub(crate) unsafe fn start_deletion(
        backend: *mut ECalMetaBackend,
        ids: *const GSList,
        scope: ECalObjModType,
    ) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each object, and `Rows` its rows.
        unsafe {
            let Deletion {
                uid,
                cache,
                rows,
                from,
            } = Deletion::of(backend, ids, scope)?;
            let zone = occurrence::zone_of_start(cache.as_ptr(), series_in(&rows)?);
            if zone.is_some() && i_cal_time_is_date(from.as_ptr()) != GFALSE {
                return None;
            }
            let goes = |row: &*mut ICalComponent| {
                occurrence::time_of(cache.as_ptr(), *row)
                    .is_some_and(|time| i_cal_time_compare(time.as_ptr(), from.as_ptr()) >= 0)
            };
            let gone = rows.events().filter(goes);
            let gone = gone.filter_map(|row| files::occurrence_of(row)).collect();
            let until = Until::before(from, zone);
            END.set(Some(End { uid, gone, until }));
        }
        Some(Self { text: None })
    }

    /// Corrects the rows and the events `saved` after EDS deleted the occurrences.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `saved` a list of components or NULL.
    pub(crate) unsafe fn finish_deletion(
        &self,
        backend: *mut ECalMetaBackend,
        saved: *const GSList,
    ) {
        let Some(uid) = END.with_borrow(|end| Some(cstring_lossy(&end.as_ref()?.uid))) else {
            return;
        };
        // SAFETY: the contract of this function. `rows` keeps its components alive.
        unsafe {
            let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
                return;
            };
            let cache = cache.as_ptr();
            // A deletion of the whole series needs its rows for the upload.
            if e_cal_cache_contains(cache, uid.as_ptr(), ptr::null(), E_CACHE_EXCLUDE_DELETED)
                == GFALSE
            {
                return;
            }
            for link in std::iter::successors(saved.as_ref(), |link| link.next.as_ref()) {
                write_until(cache, link.data.cast());
            }
            self.drop_rows(backend);
            let extra = component_extra(cache, &uid.to_string_lossy());
            let extra = extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr());
            for row in Rows::of(cache, &uid).components() {
                if write_until(cache, row)
                    && !missing_files::put_waiting_row(cache, &uid, row, extra)
                {
                    tracing::warn!("could not correct the end of a series");
                }
            }
        }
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

/// The deletion of an occurrence and all later ones.
struct Deletion {
    uid: String,
    cache: Owned<ECalCache>,
    rows: Rows,
    /// The time of the occurrence, with its zone.
    from: Owned<ICalTime>,
}

impl Deletion {
    /// The deletion of the one id in `ids`, or `None` for a different deletion.
    ///
    /// # Safety
    ///
    /// As for [`Split::start_deletion`].
    unsafe fn of(
        backend: *mut ECalMetaBackend,
        ids: *const GSList,
        scope: ECalObjModType,
    ) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each object, and `Rows` its rows.
        unsafe {
            let link = ids.as_ref().filter(|link| link.next.is_null())?;
            let id: *mut ECalComponentId = link.data.cast();
            if scope != E_CAL_OBJ_MOD_THIS_AND_FUTURE || id.is_null() {
                return None;
            }
            let rid = e_cal_component_id_get_rid(id);
            if rid.is_null() {
                return None;
            }
            let uid = read_string(e_cal_component_id_get_uid(id))?;
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
            let rows = Rows::of(cache.as_ptr(), &cstring_lossy(&uid));
            let from = Owned::from_raw(i_cal_time_new_from_string(rid))?;
            if i_cal_time_is_null_time(from.as_ptr()) != GFALSE {
                return None;
            }
            let zone = occurrence::zone_of_start(cache.as_ptr(), series_in(&rows)?);
            if let Some(zone) = zone.filter(|_| i_cal_time_is_utc(from.as_ptr()) == GFALSE) {
                i_cal_time_set_timezone(from.as_ptr(), zone.as_ptr());
            }
            Some(Self {
                uid,
                cache,
                rows,
                from,
            })
        }
    }
}

/// Whether the deletion of the occurrence in `ids` and all later ones leaves none.
///
/// EDS before 3.57.3 then writes a rule with no end, so the series would have more occurrences.
///
/// # Safety
///
/// As for [`Split::start_deletion`].
pub(crate) unsafe fn deletes_all(
    backend: *mut ECalMetaBackend,
    ids: *const GSList,
    scope: ECalObjModType,
) -> bool {
    // SAFETY: the contract of this function. `deletion` keeps its events alive.
    unsafe {
        let Some(deletion) = Deletion::of(backend, ids, scope) else {
            return false;
        };
        let (cache, from) = (deletion.cache.as_ptr(), &deletion.from);
        let is_before = |row: *mut ICalComponent| {
            occurrence::time_of(cache, row)
                .is_some_and(|time| i_cal_time_compare(time.as_ptr(), from.as_ptr()) < 0)
        };
        series_in(&deletion.rows).is_some_and(|series| occurrence::is_first(cache, series, from))
            && !deletion.rows.events().any(is_before)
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

/// Corrects the end of `series` before its save.
///
/// For a rule with a `COUNT`, this function also writes the date of the last occurrence.
///
/// EDS does this for a split, but not for a deletion of all later occurrences. The save needs
/// the date to find an occurrence after the end that only another client changed.
///
/// # Safety
///
/// `backend` must be a live instance, and `series` must be live.
pub(crate) unsafe fn write_end(backend: *mut ECalMetaBackend, series: *mut ECalComponent) {
    // SAFETY: the contract of this function. This function owns the reference to the cache.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return;
        };
        write_until(cache.as_ptr(), series);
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

/// Corrects the end of `component` if EDS wrote a wrong one in this thread. The result tells it.
///
/// # Safety
///
/// `cache` must be live, and `component` NULL or live.
unsafe fn write_until(cache: *mut ECalCache, component: *mut ECalComponent) -> bool {
    END.with_borrow(|end| {
        let Some(end) = end.as_ref().filter(|_| !component.is_null()) else {
            return false;
        };
        let Some(until) = &end.until else {
            return false;
        };
        let write = || {
            // SAFETY: the contract of this function. `Owned` frees each object.
            unsafe {
                let event = e_cal_component_get_icalcomponent(component);
                if read_string(i_cal_component_get_uid(event)).as_ref() != Some(&end.uid) {
                    return None;
                }
                let line = i_cal_component_get_first_property(event, I_CAL_RRULE_PROPERTY);
                let line = Owned::from_raw(line)?;
                let rule = Owned::from_raw(i_cal_property_get_rrule(line.as_ptr()))?;
                let now = Owned::from_raw(i_cal_recurrence_get_until(rule.as_ptr()));
                let now = now.filter(|now| i_cal_time_is_null_time(now.as_ptr()) == GFALSE);
                let is_wrong = match (&now, &until.misread) {
                    (Some(now), Some(misread)) => {
                        let is = |time: &Owned<_>| i_cal_time_compare(now.as_ptr(), time.as_ptr());
                        is(misread) == 0 && is(&until.correct) != 0
                    }
                    (Some(_), None) => false,
                    // From the first occurrence on, EDS writes a `COUNT` of 0, which is no end.
                    (None, _) => i_cal_recurrence_get_count(rule.as_ptr()) == 0,
                };
                if is_wrong {
                    i_cal_recurrence_set_until(rule.as_ptr(), until.correct.as_ptr());
                    i_cal_property_set_rrule(line.as_ptr(), rule.as_ptr());
                }
                // The start is an occurrence also if the rule ends before it.
                let has_start = occurrence::has_occurrence(cache, event, &until.from);
                if has_start {
                    let date = i_cal_property_new_exdate(until.from.as_ptr());
                    i_cal_component_take_property(event, date);
                }
                (is_wrong || has_start).then_some(())
            }
        };
        write().is_some()
    })
}

/// The series in `rows`, which own it.
fn series_in(rows: &Rows) -> Option<*mut ICalComponent> {
    // SAFETY: `rows` has live events.
    rows.events()
        .find(|row| unsafe { files::occurrence_of(*row) }.is_none())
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
        let Some(series) = series_in(rows) else {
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
