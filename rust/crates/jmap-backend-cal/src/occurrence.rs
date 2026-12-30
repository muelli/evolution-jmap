// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The occurrence that an editor shows if the user did not change it before.
//!
//! No row has such an occurrence. The client makes it from the series, in `add_instance_cb`
//! of `ECalClient`. An occurrence that still has the rules of its series reads as one with none.

use std::ptr;

use eds_sys::{
    ECalCache, ICalComponent, ICalTime, e_cal_cache_resolve_timezone_cb,
    e_cal_component_datetime_free, e_cal_component_datetime_new, e_cal_component_get_icalcomponent,
    e_cal_component_new_from_icalcomponent, e_cal_component_set_dtend, e_cal_component_set_dtstart,
    e_cal_recur_generate_instances_sync, i_cal_component_clone, i_cal_component_get_recurrenceid,
    i_cal_component_set_recurrenceid, i_cal_time_adjust, i_cal_time_clone, i_cal_time_compare,
    i_cal_time_get_tzid, i_cal_time_is_null_time, i_cal_timezone_get_utc_timezone,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, gboolean, gpointer};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard;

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
        let end = Owned::from_raw(i_cal_time_clone(rid.as_ptr()))?;
        i_cal_time_adjust(end.as_ptr(), 1, 0, 0, 0);
        let mut wanted = Wanted {
            rid: rid.as_ptr(),
            times: None,
        };
        e_cal_recur_generate_instances_sync(
            series.as_ptr(),
            rid.as_ptr(),
            end.as_ptr(),
            Some(generated),
            (&raw mut wanted).cast(),
            Some(e_cal_cache_resolve_timezone_cb),
            cache.cast(),
            i_cal_timezone_get_utc_timezone(),
            cancellable,
            ptr::null_mut(),
        );
        let (start, end) = wanted.times?;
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
