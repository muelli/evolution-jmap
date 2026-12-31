// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The changed occurrences that a series loses when EDS splits it.
//!
//! For a change of an occurrence and all later ones, EDS ends the series before that occurrence
//! and creates a new one from it on. But `ECalMetaBackend` keeps the rows of the changed
//! occurrences after the end, so the calendar shows these days two times. The local calendar
//! of EDS removes them, and this module does the same.
//!
//! EDS also writes a wrong day for a deleted occurrence in a zone that it does not know, which
//! this module corrects.
//!
//! For a deletion of an occurrence and all later ones, EDS reads some times in a wrong time zone.
//! This module then corrects the rows and the end of the rule. It also puts back a changed
//! occurrence before the end that EDS drops, because EDS compares its local time with UTC.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::ptr::{self, NonNull};

use eds_sys::{
    E_CACHE_EXCLUDE_DELETED, E_CACHE_IS_ONLINE, E_CAL_OBJ_MOD_ONLY_THIS, E_CAL_OBJ_MOD_THIS,
    E_CAL_OBJ_MOD_THIS_AND_FUTURE, E_OFFLINE_STATE_SYNCED, ECalCache, ECalComponent,
    ECalComponentId, ECalMetaBackend, ECalObjModType, I_CAL_EXDATE_PROPERTY, I_CAL_RRULE_PROPERTY,
    ICalComponent, ICalTime, ICalTimezone, e_cal_backend_notify_component_created,
    e_cal_backend_notify_component_removed, e_cal_cache_contains, e_cal_cache_get_offline_state,
    e_cal_cache_remove_component, e_cal_cache_resolve_timezone_cb, e_cal_component_clone,
    e_cal_component_get_icalcomponent, e_cal_component_get_id, e_cal_component_has_recurrences,
    e_cal_component_id_free, e_cal_component_id_get_rid, e_cal_component_id_get_uid,
    e_cal_component_new_from_string, e_cal_meta_backend_ref_cache, e_cal_recur_ensure_end_dates,
    e_cal_util_is_first_instance, i_cal_component_as_ical_string, i_cal_component_get_dtstart,
    i_cal_component_get_first_property, i_cal_component_get_next_property,
    i_cal_component_get_recurrenceid, i_cal_component_get_uid, i_cal_component_take_property,
    i_cal_property_get_exdate, i_cal_property_get_rrule, i_cal_property_new_exdate,
    i_cal_property_set_exdate, i_cal_property_set_rrule, i_cal_property_take_parameter,
    i_cal_recur_iterator_new, i_cal_recur_iterator_next, i_cal_recurrence_get_count,
    i_cal_recurrence_get_until, i_cal_recurrence_set_count, i_cal_recurrence_set_until,
    i_cal_time_adjust, i_cal_time_as_ical_string, i_cal_time_clone, i_cal_time_compare,
    i_cal_time_convert_to_zone, i_cal_time_get_timezone, i_cal_time_is_date,
    i_cal_time_is_null_time, i_cal_time_is_utc, i_cal_time_new_from_string,
    i_cal_time_set_timezone, i_cal_timezone_get_utc_timezone,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_slist_free, g_slist_prepend, g_slist_reverse,
    gchar,
};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::owned::Owned;

use crate::backend::component_extra;
use crate::missing_files::{self, Rows};
use crate::moved_rows::MovedDays;
use crate::{files, occurrence};

/// The end of a series.
struct End {
    uid: String,
    /// The `RECURRENCE-ID` of each row that goes.
    gone: BTreeSet<String>,
    until: Option<Until>,
    /// The changed occurrences that stay after a deletion.
    kept: Vec<Owned<ECalComponent>>,
    /// The open local files of those that EDS can drop.
    files: Vec<(PathBuf, File)>,
    day: Option<Day>,
}

/// The one occurrence that a client deletes, if EDS writes a wrong `EXDATE` for it.
struct Day {
    misread: Owned<ICalTime>,
    /// The same digits in the time zone of the start.
    local: Owned<ICalTime>,
}

/// The `UNTIL` for a deletion.
struct Until {
    /// The first deleted occurrence.
    from: Owned<ICalTime>,
    /// The same time in the time zone of the start.
    local: Owned<ICalTime>,
    /// The ends that EDS can write or keep. EDS before 3.57.3 reads the UTC time in the time zone
    /// of the series, and each EDS shows a zone such as `Etc/GMT-5` as UTC.
    misread: Vec<Owned<ICalTime>>,
    correct: Owned<ICalTime>,
    /// The number of occurrences that stay, for a rule with a `COUNT`.
    count: Option<i32>,
}

impl Until {
    /// # Safety
    ///
    /// `from` and `series` must be live, and `zone` valid.
    unsafe fn before(
        from: Owned<ICalTime>,
        zone: Option<NonNull<ICalTimezone>>,
        series: *mut ICalComponent,
    ) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each new time.
        unsafe {
            let Some(zone) = zone else {
                let correct = Owned::from_raw(i_cal_time_clone(from.as_ptr()))?;
                let is_date = i_cal_time_is_date(from.as_ptr()) != GFALSE;
                let (days, seconds) = if is_date { (-1, 0) } else { (0, -1) };
                i_cal_time_adjust(correct.as_ptr(), days, 0, 0, seconds);
                let start = Owned::from_raw(i_cal_component_get_dtstart(series))?;
                let count = count_before(series, &start, &from);
                return Some(Self {
                    local: Owned::from_raw(i_cal_time_clone(from.as_ptr()))?,
                    from,
                    misread: Vec::new(),
                    correct,
                    count,
                });
            };
            let start = Owned::from_raw(i_cal_component_get_dtstart(series))?;
            // libical knows the correct zone of the start, also if EDS does not.
            let own_zone = NonNull::new(i_cal_time_get_timezone(start.as_ptr())).unwrap_or(zone);
            let utc = i_cal_timezone_get_utc_timezone();
            let in_zone = |time: &Owned<ICalTime>, zone: *mut ICalTimezone| {
                let time = Owned::from_raw(i_cal_time_clone(time.as_ptr()))?;
                i_cal_time_set_timezone(time.as_ptr(), zone);
                Some(time)
            };
            let one_second_before = |time: &Owned<ICalTime>| {
                let end = Owned::from_raw(i_cal_time_convert_to_zone(time.as_ptr(), utc))?;
                i_cal_time_adjust(end.as_ptr(), 0, 0, 0, -1);
                Some(end)
            };
            let local = Owned::from_raw(i_cal_time_convert_to_zone(from.as_ptr(), zone.as_ptr()))?;
            let from_utc = Owned::from_raw(i_cal_time_convert_to_zone(from.as_ptr(), utc))?;
            let count = count_before(series, &in_zone(&start, utc)?, &in_zone(&local, utc)?);
            i_cal_time_set_timezone(local.as_ptr(), own_zone.as_ptr());
            Some(Self {
                misread: vec![
                    one_second_before(&in_zone(&from_utc, own_zone.as_ptr())?)?,
                    one_second_before(&from_utc)?,
                ],
                correct: one_second_before(&local)?,
                count,
                local,
                from,
            })
        }
    }
}

/// The `UNTIL` of `series`.
///
/// # Safety
///
/// `series` must be live.
unsafe fn end_of(series: *mut ICalComponent) -> Option<Owned<ICalTime>> {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let line = i_cal_component_get_first_property(series, I_CAL_RRULE_PROPERTY);
        let line = Owned::from_raw(line)?;
        let rule = Owned::from_raw(i_cal_property_get_rrule(line.as_ptr()))?;
        let end = Owned::from_raw(i_cal_recurrence_get_until(rule.as_ptr()))?;
        (i_cal_time_is_null_time(end.as_ptr()) == GFALSE).then_some(end)
    }
}

/// The number of occurrences that the rule of `series` gives from `start` until before `end`.
///
/// The result is `None` for a rule with no `COUNT`.
///
/// # Safety
///
/// `series`, `start` and `end` must be live.
unsafe fn count_before(
    series: *mut ICalComponent,
    start: &Owned<ICalTime>,
    end: &Owned<ICalTime>,
) -> Option<i32> {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let line = Owned::from_raw(i_cal_component_get_first_property(
            series,
            I_CAL_RRULE_PROPERTY,
        ))?;
        let rule = Owned::from_raw(i_cal_property_get_rrule(line.as_ptr()))?;
        let all = i_cal_recurrence_get_count(rule.as_ptr());
        if all <= 0 {
            return None;
        }
        let times = Owned::from_raw(i_cal_recur_iterator_new(rule.as_ptr(), start.as_ptr()))?;
        let is_before = |_: &i32| {
            Owned::from_raw(i_cal_recur_iterator_next(times.as_ptr())).is_some_and(|time| {
                i_cal_time_is_null_time(time.as_ptr()) == GFALSE
                    && i_cal_time_compare(time.as_ptr(), end.as_ptr()) < 0
            })
        };
        i32::try_from((0..all).take_while(is_before).count()).ok()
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
    /// The result is `None` if EDS changes the whole series or nothing.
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
            let gone = rows_after(backend, cache.as_ptr(), &rows, &from);
            let mut until = None;
            if let Some(series) = series_in(&rows) {
                occurrence::write_time_before(cache.as_ptr(), series, event, &from);
                // A date stays as it is, and EDS does not see an earlier additional one.
                if replaces_series(cache.as_ptr(), &rows, event) {
                    return None;
                }
                // The editor can show an occurrence that is gone. An additional one can also be
                // before the start, and the rule can give no day at the start. Then no regular
                // occurrence stays, and EDS writes a wrong end.
                let start = occurrence::start_of(cache.as_ptr(), series);
                let is_empty = start
                    .is_some_and(|start| i_cal_time_compare(from.as_ptr(), start.as_ptr()) <= 0);
                // EDS compares an end in UTC with the local time of the occurrence. It then does
                // not see a late occurrence, and keeps the end.
                let kept = end_of(series)
                    .filter(|end| i_cal_time_compare(end.as_ptr(), from.as_ptr()) >= 0);
                let zone = occurrence::zone_of_start(cache.as_ptr(), series);
                until = Until::before(from, zone, series)
                    .filter(|until| is_empty || until.count == Some(0) || kept.is_some());
                if let Some(until) = &mut until {
                    until.misread.extend(kept);
                }
            }
            let text = take_string(i_cal_component_as_ical_string(event));
            END.set(Some(End {
                uid,
                gone,
                until,
                kept: Vec::new(),
                files: Vec::new(),
                day: None,
            }));
            Some(Self {
                text: text.map(|text| cstring_lossy(&text)),
            })
        }
    }

    /// The edit for EDS, or the id of a deletion, with a time that no occurrence has.
    pub(crate) fn text(&self) -> Option<&CStr> {
        self.text.as_deref()
    }

    /// Corrects the rows and the events `saved` after EDS split the series.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `saved` a list of components or NULL.
    pub(crate) unsafe fn finish(&self, backend: *mut ECalMetaBackend, saved: *const GSList) {
        let Some(uid) = END.with_borrow(|end| Some(cstring_lossy(&end.as_ref()?.uid))) else {
            return;
        };
        // SAFETY: the contract of this function. `cache` lives until the end of the block.
        unsafe {
            self.drop_rows(backend);
            let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
                return;
            };
            correct_all(cache.as_ptr(), saved);
            correct_rows(cache.as_ptr(), &uid);
        }
    }

    /// Starts the deletion of the one occurrence in `ids`, or of this one and all later ones.
    ///
    /// The result is `None` if EDS makes no fault in this deletion.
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
            } = Deletion::of(backend, ids)?;
            if scope == E_CAL_OBJ_MOD_THIS || scope == E_CAL_OBJ_MOD_ONLY_THIS {
                let local = occurrence::correct_time(cache.as_ptr(), series_in(&rows)?, &from)?;
                let utc = i_cal_timezone_get_utc_timezone();
                let misread = Owned::from_raw(i_cal_time_convert_to_zone(from.as_ptr(), utc))?;
                END.set(Some(End {
                    uid,
                    gone: BTreeSet::new(),
                    until: None,
                    kept: Vec::new(),
                    files: Vec::new(),
                    day: Some(Day { misread, local }),
                }));
                return Some(Self { text: None });
            }
            if scope != E_CAL_OBJ_MOD_THIS_AND_FUTURE {
                return None;
            }
            let zone = occurrence::zone_of_start(cache.as_ptr(), series_in(&rows)?);
            if zone.is_some() && i_cal_time_is_date(from.as_ptr()) != GFALSE {
                return None;
            }
            let moved = MovedDays::of(backend, cache.as_ptr(), &rows);
            let goes = |row: &*mut ICalComponent| {
                moved
                    .time_of(cache.as_ptr(), *row)
                    .is_some_and(|time| i_cal_time_compare(time.as_ptr(), from.as_ptr()) >= 0)
            };
            let gone = rows.events().filter(goes);
            let gone: BTreeSet<_> = gone.filter_map(|row| files::occurrence_of(row)).collect();
            let stays = |row: &*mut ECalComponent| {
                let id = files::occurrence_of(e_cal_component_get_icalcomponent(*row));
                id.is_some_and(|id| !gone.contains(&id))
            };
            let kept = rows.components().filter(stays);
            let kept = kept.filter_map(|row| Owned::from_raw(e_cal_component_clone(row)));
            let kept: Vec<_> = kept.collect();
            let files = files_before(cache.as_ptr(), &kept, &from);
            let id = occurrence::before_first(cache.as_ptr(), series_in(&rows)?, &from);
            let mut until = Until::before(from, zone, series_in(&rows)?);
            if let Some(until) = until.as_mut().filter(|_| id.is_some()) {
                let ends = until.misread.iter().chain([&until.correct]);
                let ends = ends.filter_map(|end| Owned::from_raw(i_cal_time_clone(end.as_ptr())));
                let ends: Vec<_> = ends.inspect(occurrence::go_back).collect();
                until.misread.extend(ends);
            }
            END.set(Some(End {
                uid,
                gone,
                until,
                kept,
                files,
                day: None,
            }));
            let text = id.and_then(|id| take_string(i_cal_time_as_ical_string(id.as_ptr())));
            Some(Self {
                text: text.map(|text| cstring_lossy(&text)),
            })
        }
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
            correct_all(cache, saved);
            self.drop_rows(backend);
            let extra = component_extra(cache, &uid.to_string_lossy());
            let extra = extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr());
            // Online, the answer of the server gave the rows.
            let (series, none) = (ptr::null(), ptr::null_mut());
            let state =
                e_cal_cache_get_offline_state(cache, uid.as_ptr(), series, none, ptr::null_mut());
            let waits = state != E_OFFLINE_STATE_SYNCED;
            let kept = END.with_borrow_mut(|end| {
                let end = end.as_mut()?;
                Some((
                    std::mem::take(&mut end.kept),
                    std::mem::take(&mut end.files),
                ))
            });
            let (kept, files) = kept.unwrap_or_default();
            let is_lost = |row: &Owned<ECalComponent>| waits && !has_row(cache, row.as_ptr());
            let lost: Vec<_> = kept.into_iter().filter(is_lost).collect();
            if !lost.is_empty() {
                write_again(files);
            }
            for row in &lost {
                if missing_files::put_waiting_row(cache, &uid, row.as_ptr(), extra, ptr::null_mut())
                {
                    e_cal_backend_notify_component_created(backend.cast(), row.as_ptr());
                } else {
                    tracing::warn!("could not put back an occurrence before the end of a series");
                }
            }
            if !lost.is_empty() {
                missing_files::restore_rows(backend, &[uid.to_string_lossy().into_owned()].into());
            }
            correct_rows(cache, &uid);
        }
    }

    /// Removes the rows after the end from the cache, and tells the clients.
    ///
    /// Offline, EDS stored them again. Online, the answer of the server has none of them.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance.
    unsafe fn drop_rows(&self, backend: *mut ECalMetaBackend) {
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

/// The deletion of an occurrence, with or without all later ones.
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
    unsafe fn of(backend: *mut ECalMetaBackend, ids: *const GSList) -> Option<Self> {
        // SAFETY: the contract of this function. `Owned` frees each object, and `Rows` its rows.
        unsafe {
            let link = ids.as_ref().filter(|link| link.next.is_null())?;
            let id: *mut ECalComponentId = link.data.cast();
            if id.is_null() {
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
    if scope != E_CAL_OBJ_MOD_THIS_AND_FUTURE {
        return false;
    }
    // SAFETY: the contract of this function. `deletion` keeps its events alive.
    unsafe {
        let Some(deletion) = Deletion::of(backend, ids) else {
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

/// The components of a save. The list does not own those of EDS.
pub(crate) struct Left {
    list: *mut GSList,
    /// The components that EDS dropped.
    _put_back: Vec<Owned<ECalComponent>>,
}

impl Left {
    pub(crate) fn as_ptr(&self) -> *const GSList {
        self.list
    }
}

impl Drop for Left {
    fn drop(&mut self) {
        // SAFETY: this value owns the list.
        unsafe { g_slist_free(self.list) };
    }
}

/// The components that the series of `instances` has after the split, or `None` for no change.
///
/// # Safety
///
/// `instances` must be NULL or a valid list of components, and must outlive the result.
pub(crate) unsafe fn instances_left(instances: *const GSList) -> Option<Left> {
    // SAFETY: the contract of this function.
    unsafe {
        let links = || std::iter::successors(instances.as_ref(), |link| link.next.as_ref());
        let components = || links().map(|link| link.data.cast::<ECalComponent>());
        let put_back = lost_from(components());
        if put_back.is_empty() && !components().any(|one| is_after_end(one)) {
            return None;
        }
        let left = components().filter(|one| !is_after_end(*one));
        let left = left.chain(put_back.iter().map(Owned::as_ptr));
        let list = left.fold(ptr::null_mut(), |list, one| {
            g_slist_prepend(list, one.cast())
        });
        Some(Left {
            list: g_slist_reverse(list),
            _put_back: put_back,
        })
    }
}

/// The occurrences that stay after the deletion of this thread and that `rows` does not have.
///
/// The result is empty if `rows` is not the series of the deletion.
///
/// # Safety
///
/// Each of `rows` must be NULL or live.
unsafe fn lost_from(rows: impl Iterator<Item = *mut ECalComponent>) -> Vec<Owned<ECalComponent>> {
    END.with_borrow(|end| {
        let Some(end) = end.as_ref().filter(|end| !end.kept.is_empty()) else {
            return Vec::new();
        };
        // SAFETY: the contract of this function, and `kept` has live components.
        unsafe {
            let id_of = |row| files::occurrence_of(e_cal_component_get_icalcomponent(row));
            let mut present = BTreeSet::new();
            for row in rows.filter(|row| !row.is_null()) {
                let uid = i_cal_component_get_uid(e_cal_component_get_icalcomponent(row));
                if read_string(uid).as_ref() != Some(&end.uid) {
                    return Vec::new();
                }
                present.insert(id_of(row));
            }
            let lost = end.kept.iter().map(Owned::as_ptr);
            let lost = lost.filter(|row| !present.contains(&id_of(*row)));
            lost.filter_map(|row| Owned::from_raw(e_cal_component_clone(row)))
                .collect()
        }
    })
}

/// Opens the local files of the `rows` less than one day before `end`.
///
/// EDS deletes the files of a row that it drops, and a new file is on no server. The UTC offset
/// is always less than one day, so EDS drops no earlier row.
///
/// # Safety
///
/// `cache`, `rows` and `end` must be live.
unsafe fn files_before(
    cache: *mut ECalCache,
    rows: &[Owned<ECalComponent>],
    end: &Owned<ICalTime>,
) -> Vec<(PathBuf, File)> {
    // SAFETY: the contract of this function. `Owned` frees each time.
    unsafe {
        let Some(day_before) = Owned::from_raw(i_cal_time_clone(end.as_ptr())) else {
            return Vec::new();
        };
        i_cal_time_adjust(day_before.as_ptr(), -1, 0, 0, 0);
        let events = rows
            .iter()
            .map(|row| e_cal_component_get_icalcomponent(row.as_ptr()));
        let near = events.filter(|event| {
            occurrence::time_of(cache, *event)
                .is_some_and(|time| i_cal_time_compare(time.as_ptr(), day_before.as_ptr()) > 0)
        });
        let paths = near.flat_map(|event| files::local_files(event));
        paths
            .filter_map(|(_, path)| File::open(&path).ok().map(|file| (path, file)))
            .collect()
    }
}

/// Writes each of `files` that EDS deleted again.
fn write_again(files: Vec<(PathBuf, File)>) {
    for (path, mut content) in files {
        let written =
            File::create_new(&path).and_then(|mut file| std::io::copy(&mut content, &mut file));
        match written {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                tracing::warn!(%error, "could not write a local file again");
            }
            _ => {}
        }
    }
}

/// Whether `cache` has `row`, and not only its deletion that waits for the upload.
///
/// # Safety
///
/// `cache` and `row` must be live.
unsafe fn has_row(cache: *mut ECalCache, row: *mut ECalComponent) -> bool {
    // SAFETY: the contract of this function. The id is freed here.
    unsafe {
        let id = e_cal_component_get_id(row);
        let (uid, rid) = (
            e_cal_component_id_get_uid(id),
            e_cal_component_id_get_rid(id),
        );
        let has_row = e_cal_cache_contains(cache, uid, rid, E_CACHE_EXCLUDE_DELETED);
        e_cal_component_id_free(id.cast());
        has_row != GFALSE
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
        correct(cache.as_ptr(), series);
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

/// [`correct`] for each component in the list `saved`.
///
/// # Safety
///
/// `cache` must be live, and `saved` a list of components or NULL.
unsafe fn correct_all(cache: *mut ECalCache, saved: *const GSList) {
    // SAFETY: the contract of this function.
    unsafe {
        for link in std::iter::successors(saved.as_ref(), |link| link.next.as_ref()) {
            correct(cache, link.data.cast());
        }
    }
}

/// [`correct`] for each row of the series `uid` in `cache`.
///
/// # Safety
///
/// `cache` must be live.
unsafe fn correct_rows(cache: *mut ECalCache, uid: &CString) {
    // SAFETY: the contract of this function. `Rows` keeps its components alive.
    unsafe {
        let extra = component_extra(cache, &uid.to_string_lossy());
        let extra = extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr());
        for row in Rows::of(cache, uid).components() {
            if correct(cache, row)
                && !missing_files::put_waiting_row(cache, uid, row, extra, ptr::null_mut())
            {
                tracing::warn!("could not correct the end of a series in the calendar");
            }
        }
    }
}

/// Corrects what EDS wrote for the change of this thread in `component`. The result tells if it
/// was wrong.
///
/// # Safety
///
/// `cache` must be live, and `component` NULL or live.
unsafe fn correct(cache: *mut ECalCache, component: *mut ECalComponent) -> bool {
    // SAFETY: the contract of this function.
    unsafe { write_until(cache, component) || write_day(component) }
}

/// Gives the `EXDATE` of the deleted occurrence its time zone in `component`.
///
/// # Safety
///
/// `component` must be NULL or live.
unsafe fn write_day(component: *mut ECalComponent) -> bool {
    END.with_borrow(|end| {
        let Some(end) = end.as_ref().filter(|_| !component.is_null()) else {
            return false;
        };
        let Some(day) = &end.day else {
            return false;
        };
        // SAFETY: the contract of this function. `Owned` frees each object.
        unsafe {
            let event = e_cal_component_get_icalcomponent(component);
            if read_string(i_cal_component_get_uid(event)).as_ref() != Some(&end.uid) {
                return false;
            }
            let mut line = i_cal_component_get_first_property(event, I_CAL_EXDATE_PROPERTY);
            while let Some(date) = Owned::from_raw(line) {
                let time = Owned::from_raw(i_cal_property_get_exdate(date.as_ptr()));
                // The other dates of the series have a time zone, so they are not in UTC.
                if time.is_some_and(|time| {
                    i_cal_time_is_utc(time.as_ptr()) != GFALSE
                        && i_cal_time_compare(time.as_ptr(), day.misread.as_ptr()) == 0
                }) {
                    i_cal_property_set_exdate(date.as_ptr(), day.local.as_ptr());
                    if let Some(name) = occurrence::zone_name_of_start(event) {
                        i_cal_property_take_parameter(date.as_ptr(), name);
                    }
                    return true;
                }
                line = i_cal_component_get_next_property(event, I_CAL_EXDATE_PROPERTY);
            }
            false
        }
    })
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
                let count = i_cal_recurrence_get_count(rule.as_ptr());
                let is_wrong = match &now {
                    Some(now) => {
                        let is =
                            |time: &Owned<_>| i_cal_time_compare(now.as_ptr(), time.as_ptr()) == 0;
                        until.misread.iter().any(is) && !is(&until.correct)
                    }
                    // From the first occurrence on, EDS writes a `COUNT` of 0, which is no end.
                    None => count == 0 || until.count.is_some_and(|correct| correct != count),
                };
                if is_wrong {
                    let correct = until.count.unwrap_or(0);
                    i_cal_recurrence_set_count(rule.as_ptr(), correct);
                    if correct == 0 {
                        i_cal_recurrence_set_until(rule.as_ptr(), until.correct.as_ptr());
                    }
                    i_cal_property_set_rrule(line.as_ptr(), rule.as_ptr());
                }
                // The start is an occurrence also if the rule ends before it.
                let start = occurrence::start_of(cache, event);
                let later = start.filter(|start| {
                    i_cal_time_compare(start.as_ptr(), until.from.as_ptr()) > 0
                        && until.count.unwrap_or(0) == 0
                });
                let time = later.as_ref().unwrap_or(&until.from);
                let has_start = occurrence::has_occurrence(cache, event, time);
                if has_start {
                    let local = later.as_ref().unwrap_or(&until.local);
                    let date = i_cal_property_new_exdate(local.as_ptr());
                    if let Some(name) = occurrence::zone_name_of_start(event) {
                        i_cal_property_take_parameter(date, name);
                    }
                    i_cal_component_take_property(event, date);
                }
                (is_wrong || has_start).then_some(())
            }
        };
        write().is_some()
    })
}

/// Whether EDS replaces the series in `rows` with the edit `event`, and does not split it.
///
/// # Safety
///
/// `cache` and `event` must be live.
unsafe fn replaces_series(cache: *mut ECalCache, rows: &Rows, event: *mut ICalComponent) -> bool {
    // SAFETY: the contract of this function. `rows` has live components, `Owned` frees the time,
    // and the callback gets the cache that it needs.
    unsafe {
        let is_series = |row: &*mut ECalComponent| {
            files::occurrence_of(e_cal_component_get_icalcomponent(*row)).is_none()
        };
        let Some(series) = rows.components().find(is_series) else {
            return false;
        };
        let time = Owned::from_raw(i_cal_component_get_recurrenceid(event));
        time.is_some_and(|time| {
            let resolve = Some(e_cal_cache_resolve_timezone_cb as _);
            e_cal_util_is_first_instance(series, time.as_ptr(), resolve, cache.cast()) != GFALSE
        })
    }
}

/// The series in `rows`, which own it.
pub(crate) fn series_in(rows: &Rows) -> Option<*mut ICalComponent> {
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
/// `backend` and `cache` must be live.
unsafe fn rows_after(
    backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    rows: &Rows,
    from: &Owned<ICalTime>,
) -> BTreeSet<String> {
    // SAFETY: the contract of this function, and `rows` has live events.
    unsafe {
        let Some(series) = series_in(rows) else {
            return BTreeSet::new();
        };
        let moved = MovedDays::of(backend, cache, rows);
        let goes = |row: &*mut ICalComponent| {
            moved.time_of(cache, *row).is_some_and(|time| {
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
    let mut failure = ptr::null_mut();
    // SAFETY: the contract of this function. The error is freed here.
    unsafe {
        if remove_row(cache, uid, row, &mut failure) {
            notify_removed(backend, row);
        } else {
            tracing::warn!("could not drop the row of an occurrence after a split");
            g_error_free(failure);
        }
    }
}

/// Removes the row of the occurrence `row` of the event `uid`, with no signal.
///
/// # Safety
///
/// `cache` and `row` must be live, and `error` NULL or a valid, currently-NULL `GError **`.
pub(crate) unsafe fn remove_row(
    cache: *mut ECalCache,
    uid: &CString,
    row: *mut ECalComponent,
    error: *mut *mut GError,
) -> bool {
    // SAFETY: the contract of this function. The id is freed here.
    unsafe {
        let id = e_cal_component_get_id(row);
        let rid = e_cal_component_id_get_rid(id);
        let is_removed = e_cal_cache_remove_component(
            cache,
            uid.as_ptr(),
            rid,
            0,
            E_CACHE_IS_ONLINE,
            ptr::null_mut(),
            error,
        );
        e_cal_component_id_free(id.cast());
        is_removed != GFALSE
    }
}

/// Tells the open views that the occurrence `row` is gone.
///
/// # Safety
///
/// `backend` and `row` must be live.
pub(crate) unsafe fn notify_removed(backend: *mut ECalMetaBackend, row: *mut ECalComponent) {
    // SAFETY: the contract of this function. The id is freed here.
    unsafe {
        let id = e_cal_component_get_id(row);
        e_cal_backend_notify_component_removed(backend.cast(), id, row, ptr::null_mut());
        e_cal_component_id_free(id.cast());
    }
}
