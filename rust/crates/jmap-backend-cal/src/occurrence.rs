// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The occurrence that an editor shows if the user did not change it before.
//!
//! No row has such an occurrence. The client makes it from the series, in `add_instance_cb`
//! of `ECalClient`. An occurrence that still has the rules of its series reads as one with none.

use std::ffi::{CStr, CString};
use std::ptr::{self, NonNull};

use eds_sys::{
    ECalCache, I_CAL_DTSTART_PROPERTY, I_CAL_EXDATE_PROPERTY, I_CAL_RECURRENCEID_PROPERTY,
    I_CAL_TZID_PARAMETER, ICalComponent, ICalParameter, ICalPropertyKind, ICalTime, ICalTimezone,
    e_cal_cache_resolve_timezone_cb, e_cal_component_datetime_free, e_cal_component_datetime_new,
    e_cal_component_get_icalcomponent, e_cal_component_new_from_icalcomponent,
    e_cal_component_set_dtend, e_cal_component_set_dtstart, e_cal_recur_generate_instances_sync,
    i_cal_component_clone, i_cal_component_get_dtstart, i_cal_component_get_first_property,
    i_cal_component_get_next_property, i_cal_component_get_recurrenceid,
    i_cal_component_remove_property, i_cal_component_set_recurrenceid,
    i_cal_component_take_property, i_cal_parameter_clone, i_cal_parameter_get_tzid,
    i_cal_property_get_exdate, i_cal_property_get_first_parameter, i_cal_property_new_recurrenceid,
    i_cal_property_set_exdate, i_cal_property_take_parameter, i_cal_time_adjust, i_cal_time_clone,
    i_cal_time_compare, i_cal_time_convert_to_zone, i_cal_time_get_timezone, i_cal_time_get_tzid,
    i_cal_time_is_date, i_cal_time_is_null_time, i_cal_time_is_utc, i_cal_time_new_from_string,
    i_cal_time_set_is_date, i_cal_time_set_timezone, i_cal_timezone_get_utc_timezone,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, gboolean, gpointer};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard;

use crate::files::occurrence_of;
use crate::missing_files::Rows;

/// What [`generated`] looks for, and what it finds.
struct Wanted {
    rid: *mut ICalTime,
    /// The start and the end of the occurrence.
    times: Option<(Owned<ICalTime>, Owned<ICalTime>)>,
}

/// Keeps the times of the occurrence that starts at the time that `data` wants.
///
/// # Safety
///
/// `start` and `end` must be live, and `data` must point to a [`Wanted`].
unsafe extern "C" fn generated(
    _series: *mut ICalComponent,
    start: *mut ICalTime,
    end: *mut ICalTime,
    data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) -> gboolean {
    guard("generated", GFALSE, || {
        // SAFETY: the contract of this function. EDS calls it only while `Wanted` lives.
        unsafe {
            let wanted = &mut *data.cast::<Wanted>();
            if i_cal_time_compare(start, wanted.rid) != 0 {
                return GTRUE;
            }
            let copy = |time| Owned::from_raw(i_cal_time_clone(time));
            wanted.times = copy(start).zip(copy(end));
            GFALSE
        }
    })
}

/// The `RECURRENCE-ID` of `event`, with its time zone from `cache`.
///
/// A row has no definition of its zone, so libical reads its time with no zone.
///
/// # Safety
///
/// `cache` and `event` must be live.
pub(crate) unsafe fn time_of(
    cache: *mut ECalCache,
    event: *mut ICalComponent,
) -> Option<Owned<ICalTime>> {
    // SAFETY: the contract of this function. `Owned` frees the time, and the cache owns the zone.
    unsafe {
        let time = Owned::from_raw(i_cal_component_get_recurrenceid(event))?;
        if i_cal_time_is_null_time(time.as_ptr()) != GFALSE {
            return None;
        }
        if let Some(zone) = zone_of(cache, event, I_CAL_RECURRENCEID_PROPERTY) {
            i_cal_time_set_timezone(time.as_ptr(), zone.as_ptr());
        }
        Some(time)
    }
}

/// The start of `event`, with its time zone.
///
/// # Safety
///
/// As for [`time_of`].
pub(crate) unsafe fn start_of(
    cache: *mut ECalCache,
    event: *mut ICalComponent,
) -> Option<Owned<ICalTime>> {
    // SAFETY: the contract of this function. `Owned` frees the time, and the cache owns the zone.
    unsafe {
        let start = Owned::from_raw(i_cal_component_get_dtstart(event))?;
        if let Some(zone) = zone_of_start(cache, event) {
            i_cal_time_set_timezone(start.as_ptr(), zone.as_ptr());
        }
        Some(start)
    }
}

/// The time zone of the property `kind` of `event`. The cache or libical owns it.
///
/// # Safety
///
/// As for [`time_of`].
unsafe fn zone_of(
    cache: *mut ECalCache,
    event: *mut ICalComponent,
    kind: ICalPropertyKind,
) -> Option<NonNull<ICalTimezone>> {
    // SAFETY: the contract of this function. `Owned` frees each object after the last use.
    unsafe {
        let property = Owned::from_raw(i_cal_component_get_first_property(event, kind))?;
        let parameter = i_cal_property_get_first_parameter(property.as_ptr(), I_CAL_TZID_PARAMETER);
        let parameter = Owned::from_raw(parameter)?;
        let name = i_cal_parameter_get_tzid(parameter.as_ptr());
        if name.is_null() {
            return None;
        }
        let none = ptr::null_mut();
        NonNull::new(e_cal_cache_resolve_timezone_cb(
            name,
            cache.cast(),
            none,
            ptr::null_mut(),
        ))
    }
}

/// The time zone of the start of `series`, or `None` for UTC, a date and a time with no zone.
///
/// # Safety
///
/// As for [`time_of`].
pub(crate) unsafe fn zone_of_start(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
) -> Option<NonNull<ICalTimezone>> {
    // SAFETY: the contract of this function.
    unsafe { zone_of(cache, series, I_CAL_DTSTART_PROPERTY) }
}

/// A copy of the `TZID` of the start of `series`, or `None` for UTC, a date and a time with no zone.
///
/// # Safety
///
/// `series` must be live.
pub(crate) unsafe fn zone_name_of_start(series: *mut ICalComponent) -> Option<*mut ICalParameter> {
    // SAFETY: the contract of this function. `Owned` frees each object after the last use.
    unsafe {
        let start = i_cal_component_get_first_property(series, I_CAL_DTSTART_PROPERTY);
        let start = Owned::from_raw(start)?;
        let name = i_cal_property_get_first_parameter(start.as_ptr(), I_CAL_TZID_PARAMETER);
        let name = i_cal_parameter_clone(Owned::from_raw(name)?.as_ptr());
        (!name.is_null()).then_some(name)
    }
}

/// Whether a rule or a date of `series` gives an occurrence at `time`.
///
/// # Safety
///
/// `cache`, `series` and `time` must be live.
pub(crate) unsafe fn has_occurrence(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    time: &Owned<ICalTime>,
) -> bool {
    // SAFETY: the contract of this function.
    unsafe { times_at(cache, series, time, ptr::null_mut()) }.is_some()
}

/// The local time of the occurrence of `series` that a client names as `time`, if that is wrong.
///
/// EDS shows a zone such as `Etc/GMT-5` as UTC, so its clients give the local time as a time in
/// UTC. libical reads the start of the series in the correct zone.
///
/// # Safety
///
/// `cache`, `series` and `time` must be live.
pub(crate) unsafe fn correct_time(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    time: &Owned<ICalTime>,
) -> Option<Owned<ICalTime>> {
    // SAFETY: the contract of this function. `Owned` frees each new object.
    unsafe {
        let zone = zone_of_start(cache, series)?;
        let start = Owned::from_raw(i_cal_component_get_dtstart(series))?;
        let own_zone = NonNull::new(i_cal_time_get_timezone(start.as_ptr()))?;
        if i_cal_time_is_date(time.as_ptr()) != GFALSE {
            return None;
        }
        let local = Owned::from_raw(i_cal_time_convert_to_zone(time.as_ptr(), zone.as_ptr()))?;
        i_cal_time_set_timezone(local.as_ptr(), own_zone.as_ptr());
        let is_wrong = i_cal_time_compare(local.as_ptr(), time.as_ptr()) != 0;
        // A row has its time in the zone of the series. No rule gives some of these occurrences.
        let is_shown =
            i_cal_time_is_utc(time.as_ptr()) == GFALSE || has_occurrence(cache, series, time);
        (is_wrong && is_shown).then_some(local)
    }
}

/// The id of the row for the occurrence `id` of `uid`, if the row has a different id.
///
/// A client can name an occurrence by its time in UTC, or by its time in the zone of the series.
/// The result is `None` if the client gave the id of a row, or if no row has this time.
///
/// # Safety
///
/// `cache` must be live.
pub(crate) unsafe fn row_at(cache: *mut ECalCache, uid: &CString, id: &CStr) -> Option<CString> {
    // SAFETY: the contract of this function. `Owned` frees each time, and `rows` its events.
    unsafe {
        let wanted = Owned::from_raw(i_cal_time_new_from_string(id.as_ptr()))?;
        let rows = Rows::of(cache, uid);
        let found = if i_cal_time_is_utc(wanted.as_ptr()) != GFALSE {
            row_with_time(cache, &rows, &wanted)?
        } else {
            let series = rows.events().find(|row| occurrence_of(*row).is_none());
            series.map(|series| add_zone(cache, series, &wanted));
            row_in_utc(cache, &rows, &wanted)?
        };
        let found = cstring_lossy(&occurrence_of(found)?);
        (*found != *id).then_some(found)
    }
}

/// The row of `rows` for the occurrence at `time`.
///
/// # Safety
///
/// `cache` and `time` must be live.
unsafe fn row_with_time(
    cache: *mut ECalCache,
    rows: &Rows,
    time: &Owned<ICalTime>,
) -> Option<*mut ICalComponent> {
    // SAFETY: the contract of this function, and `rows` keeps its events alive.
    rows.events()
        .find(|row| unsafe { is_at(cache, *row, time) })
}

/// Gives `time` the zone of the start of `series` if it has none, and returns whether it did.
///
/// libical compares a time with no zone by its digits.
///
/// # Safety
///
/// `cache`, `series` and `time` must be live.
pub(crate) unsafe fn add_zone(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    time: &Owned<ICalTime>,
) -> bool {
    // SAFETY: the contract of this function. The cache or libical owns the zone.
    unsafe {
        let is_date = i_cal_time_is_date(time.as_ptr()) != GFALSE;
        if is_date || !i_cal_time_get_timezone(time.as_ptr()).is_null() {
            return false;
        }
        let start = start_of(cache, series);
        let zone = start.map(|start| i_cal_time_get_timezone(start.as_ptr()));
        let Some(zone) = zone.and_then(NonNull::new) else {
            return false;
        };
        i_cal_time_set_timezone(time.as_ptr(), zone.as_ptr());
        true
    }
}

/// The row of `rows` that has `time`, a time in a zone, as a time in UTC.
///
/// The result is `None` if a row has the local time, or if `time` has no zone.
///
/// # Safety
///
/// `cache` and `time` must be live.
pub(crate) unsafe fn row_in_utc(
    cache: *mut ECalCache,
    rows: &Rows,
    time: &Owned<ICalTime>,
) -> Option<*mut ICalComponent> {
    // SAFETY: the contract of this function, and `rows` keeps its events alive.
    unsafe {
        let has_zone = !i_cal_time_get_timezone(time.as_ptr()).is_null();
        if i_cal_time_is_date(time.as_ptr()) != GFALSE || !has_zone {
            return None;
        }
        let is_utc = |row: &*mut ICalComponent| {
            Owned::from_raw(i_cal_component_get_recurrenceid(*row))
                .is_some_and(|own| i_cal_time_is_utc(own.as_ptr()) != GFALSE)
        };
        let same = rows.events().filter(|row| is_at(cache, *row, time));
        let same: Vec<_> = same.collect();
        same.iter().all(is_utc).then(|| same.first().copied())?
    }
}

/// Whether `event` is the changed occurrence at `time`.
///
/// # Safety
///
/// `cache`, `event` and `time` must be live.
pub(crate) unsafe fn is_at(
    cache: *mut ECalCache,
    event: *mut ICalComponent,
    time: &Owned<ICalTime>,
) -> bool {
    // SAFETY: the contract of this function.
    unsafe { time_of(cache, event) }.is_some_and(|own| {
        // SAFETY: two live times.
        unsafe { i_cal_time_compare(own.as_ptr(), time.as_ptr()) == 0 }
    })
}

/// The local time of the row in `rows` for the occurrence that a client names as `time`, in UTC.
///
/// EDS finds a row by the text of its time, so the time in UTC makes a second row.
///
/// # Safety
///
/// `cache` and `time` must be live.
pub(crate) unsafe fn time_of_row(
    cache: *mut ECalCache,
    rows: &Rows,
    time: &Owned<ICalTime>,
) -> Option<Owned<ICalTime>> {
    // SAFETY: the contract of this function. `Owned` frees the time.
    unsafe {
        let row = row_with_time(cache, rows, time)?;
        let local = Owned::from_raw(i_cal_component_get_recurrenceid(row))?;
        (i_cal_time_is_utc(local.as_ptr()) == GFALSE).then_some(local)
    }
}

/// Writes `local`, a time in the zone of the start of `series`, as the `RECURRENCE-ID` of `event`.
///
/// # Safety
///
/// `series`, `event` and `local` must be live.
pub(crate) unsafe fn write_local_time(
    series: *mut ICalComponent,
    event: *mut ICalComponent,
    local: &Owned<ICalTime>,
) {
    // SAFETY: the contract of this function. `write_time` takes the new parameter.
    unsafe { write_time(event, local, zone_name_of_start(series)) }
}

/// Writes `time` with the zone `name` as the only `RECURRENCE-ID` of `event`.
///
/// # Safety
///
/// `event` and `time` must be live. This function takes the reference `name`.
pub(crate) unsafe fn write_time(
    event: *mut ICalComponent,
    time: &Owned<ICalTime>,
    name: Option<*mut ICalParameter>,
) {
    // SAFETY: the contract of this function. `event` takes the new property.
    unsafe {
        let old = i_cal_component_get_first_property(event, I_CAL_RECURRENCEID_PROPERTY);
        if let Some(old) = Owned::from_raw(old) {
            i_cal_component_remove_property(event, old.as_ptr());
        }
        let line = i_cal_property_new_recurrenceid(time.as_ptr());
        if let Some(name) = name {
            i_cal_property_take_parameter(line, name);
        }
        i_cal_component_take_property(event, line);
    }
}

/// Gives each `EXDATE` of `event` in UTC the time zone of the start of `series`.
///
/// EDS writes a deleted occurrence in UTC. The mapping to JMAP reads that as a local time if the
/// text has no definition of the time zone, and a row has none.
///
/// # Safety
///
/// `cache`, `series` and `event` must be live.
pub(crate) unsafe fn write_local_deletions(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    event: *mut ICalComponent,
) {
    // SAFETY: the contract of this function. `Owned` frees each object, and `dates` keeps the
    // properties alive.
    unsafe {
        let is_utc = |time: &Owned<_>| i_cal_time_is_utc(time.as_ptr()) != GFALSE;
        let zone = zone_of_start(cache, series);
        let start = Owned::from_raw(i_cal_component_get_dtstart(series));
        if zone.is_none() && start.as_ref().is_none_or(is_utc) {
            return;
        }
        let first = i_cal_component_get_first_property(event, I_CAL_EXDATE_PROPERTY);
        let dates = std::iter::successors(Owned::from_raw(first), |_| {
            let next = i_cal_component_get_next_property(event, I_CAL_EXDATE_PROPERTY);
            Owned::from_raw(next)
        });
        for date in dates.collect::<Vec<_>>() {
            let time = Owned::from_raw(i_cal_property_get_exdate(date.as_ptr()));
            let Some(time) = time.filter(is_utc) else {
                continue;
            };
            let local = match zone {
                Some(zone) => i_cal_time_convert_to_zone(time.as_ptr(), zone.as_ptr()),
                // For a series with no time zone, EDS writes the same digits.
                None => i_cal_time_clone(time.as_ptr()),
            };
            let Some(local) = Owned::from_raw(local) else {
                continue;
            };
            if zone.is_none() {
                i_cal_time_set_timezone(local.as_ptr(), ptr::null_mut());
            }
            i_cal_property_set_exdate(date.as_ptr(), local.as_ptr());
            if let Some(name) = zone_name_of_start(series) {
                i_cal_property_take_parameter(date.as_ptr(), name);
            }
        }
    }
}

/// Writes a time one second before `time` as the `RECURRENCE-ID` of the edit `event` of `series`.
///
/// If EDS finds an occurrence at this time when it splits a series, it starts the new one there.
/// It then loses the time zone and a new start in `event`. No occurrence starts one second
/// earlier, so EDS keeps the start in `event`. A date has no seconds and does not change.
///
/// EDS counts the occurrences before this time with no time zone, so it is a local time.
///
/// # Safety
///
/// `cache`, `series`, `event` and `time` must be live.
pub(crate) unsafe fn write_time_before(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    event: *mut ICalComponent,
    time: &Owned<ICalTime>,
) {
    // SAFETY: the contract of this function. `Owned` frees each new time.
    unsafe {
        let given = times_at(cache, series, time, ptr::null_mut()).map(|(start, _)| start);
        // The series can be newer than the editor, and not have this time any more.
        let converted = || {
            let zone = zone_of_start(cache, series)?;
            Owned::from_raw(i_cal_time_convert_to_zone(time.as_ptr(), zone.as_ptr()))
        };
        // EDS reads a time in an unknown zone as UTC, but here it is a local time already.
        let as_read = || Owned::from_raw(i_cal_time_clone(time.as_ptr()));
        let local = if i_cal_time_get_tzid(time.as_ptr()).is_null() {
            as_read()
        } else {
            given.or_else(converted)
        };
        if let Some(before) = local {
            i_cal_time_adjust(before.as_ptr(), 0, 0, 0, -1);
            i_cal_component_set_recurrenceid(event, before.as_ptr());
        }
    }
}

/// Keeps the start of the first occurrence.
///
/// # Safety
///
/// `start` must be live, and `data` must point to an `Option<Owned<ICalTime>>`.
unsafe extern "C" fn first(
    _series: *mut ICalComponent,
    start: *mut ICalTime,
    _end: *mut ICalTime,
    data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) -> gboolean {
    guard("first", GFALSE, || {
        // SAFETY: the contract of this function. EDS calls it only while the option lives.
        unsafe {
            *data.cast::<Option<Owned<ICalTime>>>() = Owned::from_raw(i_cal_time_clone(start));
        }
        GFALSE
    })
}

/// Whether `time` is the first occurrence that a rule or a date of `series` gives.
///
/// # Safety
///
/// `cache`, `series` and `time` must be live.
pub(crate) unsafe fn is_first(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    time: &Owned<ICalTime>,
) -> bool {
    // SAFETY: the contract of this function.
    unsafe {
        // An additional occurrence can be before the start of the series.
        let from = Owned::from_raw(i_cal_time_new_from_string(c"00010101T000000Z".as_ptr()));
        is_first_since(cache, series, time, from)
    }
}

/// A time just before `time`, if EDS from 3.57.3 on sees `time` as the first occurrence of `series`.
///
/// EDS does not see an additional occurrence that is more than a day before the start.
///
/// # Safety
///
/// `cache`, `series` and `time` must be live.
pub(crate) unsafe fn before_first(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    time: &Owned<ICalTime>,
) -> Option<Owned<ICalTime>> {
    // SAFETY: the contract of this function. `Owned` frees each new time.
    unsafe {
        let since = Owned::from_raw(i_cal_component_get_dtstart(series))?;
        i_cal_time_adjust(since.as_ptr(), -1, 0, 0, 0);
        if !is_first_since(cache, series, time, Some(since)) {
            return None;
        }
        let before = match zone_of_start(cache, series) {
            Some(_) => i_cal_time_convert_to_zone(time.as_ptr(), i_cal_timezone_get_utc_timezone()),
            None => i_cal_time_clone(time.as_ptr()),
        };
        let before = Owned::from_raw(before)?;
        // The day before a date can be a deleted occurrence, so this is a time of that day.
        i_cal_time_set_is_date(before.as_ptr(), GFALSE);
        go_back(&before);
        Some(before)
    }
}

/// Moves a date to the day before, and a time by one second.
pub(crate) fn go_back(time: &Owned<ICalTime>) {
    // SAFETY: `time` owns a live object.
    unsafe {
        let is_date = i_cal_time_is_date(time.as_ptr()) != GFALSE;
        let (days, seconds) = if is_date { (-1, 0) } else { (0, -1) };
        i_cal_time_adjust(time.as_ptr(), days, 0, 0, seconds);
    }
}

/// As [`is_first`], for the occurrences after `from`.
///
/// # Safety
///
/// As for [`is_first`].
unsafe fn is_first_since(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    time: &Owned<ICalTime>,
    from: Option<Owned<ICalTime>>,
) -> bool {
    let mut found: Option<Owned<ICalTime>> = None;
    // SAFETY: the contract of this function. `found` lives until the call returns.
    unsafe {
        let to = Owned::from_raw(i_cal_time_clone(time.as_ptr()));
        let (Some(from), Some(to)) = (from, to) else {
            return false;
        };
        i_cal_time_adjust(to.as_ptr(), 1, 0, 0, 0);
        e_cal_recur_generate_instances_sync(
            series,
            from.as_ptr(),
            to.as_ptr(),
            Some(first),
            (&raw mut found).cast(),
            Some(e_cal_cache_resolve_timezone_cb),
            cache.cast(),
            i_cal_timezone_get_utc_timezone(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        found.is_some_and(|start| i_cal_time_compare(start.as_ptr(), time.as_ptr()) == 0)
    }
}

/// The start and the end of the occurrence of `series` at `time`.
///
/// # Safety
///
/// `cache`, `series` and `time` must be live, and `cancellable` valid or NULL.
unsafe fn times_at(
    cache: *mut ECalCache,
    series: *mut ICalComponent,
    time: &Owned<ICalTime>,
    cancellable: *mut GCancellable,
) -> Option<(Owned<ICalTime>, Owned<ICalTime>)> {
    // SAFETY: the contract of this function. `wanted` lives until the call returns.
    unsafe {
        let end = Owned::from_raw(i_cal_time_clone(time.as_ptr()))?;
        i_cal_time_adjust(end.as_ptr(), 1, 0, 0, 0);
        let mut wanted = Wanted {
            rid: time.as_ptr(),
            times: None,
        };
        e_cal_recur_generate_instances_sync(
            series,
            time.as_ptr(),
            end.as_ptr(),
            Some(generated),
            (&raw mut wanted).cast(),
            Some(e_cal_cache_resolve_timezone_cb),
            cache.cast(),
            i_cal_timezone_get_utc_timezone(),
            cancellable,
            ptr::null_mut(),
        );
        wanted.times
    }
}

/// The occurrence of `series` that the edit `event` changes, as the editor showed it first.
///
/// `None` if `event` is not an occurrence, or if the series does not have it.
///
/// # Safety
///
/// `cache`, `series` and `event` must be live, and `cancellable` valid or NULL.
pub(crate) unsafe fn shown(
    cache: *mut ECalCache,
    series: &Owned<ICalComponent>,
    event: &Owned<ICalComponent>,
    cancellable: *mut GCancellable,
) -> Option<Owned<ICalComponent>> {
    // SAFETY: the contract of this function. `Owned` frees each object. `component` takes the
    // reference to `copy`, and each setter copies its value.
    unsafe {
        let rid = Owned::from_raw(i_cal_component_get_recurrenceid(event.as_ptr()))?;
        if i_cal_time_is_null_time(rid.as_ptr()) != GFALSE {
            return None;
        }
        let (start, end) = times_at(cache, series.as_ptr(), &rid, cancellable)?;
        let first = Owned::from_raw(i_cal_component_get_dtstart(series.as_ptr()))?;
        let has_zone = i_cal_time_is_utc(first.as_ptr()) != GFALSE
            || zone_name_of_start(series.as_ptr())
                .and_then(|name| Owned::from_raw(name))
                .is_some();
        if !has_zone {
            // EDS gives the times of a series with no time zone in UTC.
            for time in [&start, &end] {
                i_cal_time_set_timezone(time.as_ptr(), ptr::null_mut());
            }
        }
        let copy = i_cal_component_clone(series.as_ptr());
        i_cal_component_set_recurrenceid(copy, rid.as_ptr());
        let component = Owned::from_raw(e_cal_component_new_from_icalcomponent(copy))?;
        for (time, set) in [
            (
                &start,
                e_cal_component_set_dtstart as unsafe extern "C" fn(_, _),
            ),
            (&end, e_cal_component_set_dtend),
        ] {
            let time = time.as_ptr();
            let time = e_cal_component_datetime_new(time, i_cal_time_get_tzid(time));
            set(component.as_ptr(), time);
            e_cal_component_datetime_free(time.cast());
        }
        let shown = e_cal_component_get_icalcomponent(component.as_ptr());
        Owned::from_raw(i_cal_component_clone(shown))
    }
}
