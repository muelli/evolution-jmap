// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Time zones with an old name, such as `Asia/Calcutta`, for the rows that are already in a cache.
//!
//! EDS stores the definition of a time zone and the times in UTC only when it stores a row. If it
//! did not know the time zone then, a row shows at a wrong time until the event changes. This
//! occurs after an update from a version that did not know the old names. It also occurs when the
//! system loses the files of these names.

use std::collections::BTreeSet;
use std::ffi::CStr;
use std::ptr;

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_IS_ONLINE, E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT,
    E_CACHE_UNLOCK_ROLLBACK, E_OFFLINE_STATE_SYNCED, ECalCache, ECalComponent, EOfflineState,
    e_cache_lock, e_cache_unlock, e_cal_cache_put_component, e_cal_cache_search_with_callback,
    e_cal_component_new_from_string, e_timezone_cache_add_timezone, e_timezone_cache_get_timezone,
    i_cal_component_get_timezone, i_cal_component_new_vcalendar, i_cal_component_take_component,
};
use glib_sys::{GFALSE, GTRUE, gboolean, gchar, gpointer};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard;

use crate::marshal;

/// Gives `cache` the time zones with an old name that its rows use and that EDS does not know.
///
/// # Safety
///
/// `cache` must be a live cache that no other thread uses yet.
pub(crate) unsafe fn add_missing(cache: *mut ECalCache) {
    let mut names = BTreeSet::new();
    // SAFETY: the contract of this function. The zone is only compared with NULL.
    unsafe {
        for_each_row(cache, &mut |row| {
            names.extend(old_names(row.text).map(str::to_owned));
        });
        names.retain(|name| !is_known(cache, name));
        if names.is_empty() {
            return;
        }
        let is_done = all_or_nothing(cache, || {
            names.retain(|name| add(cache, name));
            store_again(cache, &names)
        });
        tracing::info!(
            ?names,
            is_done,
            "gave the calendar time zones with old names"
        );
    }
}

/// Runs `change` in one transaction. After a failure, the next start can do it again.
///
/// # Safety
///
/// `cache` must be live, and this thread must not hold its lock.
pub(crate) unsafe fn all_or_nothing(cache: *mut ECalCache, change: impl FnOnce() -> bool) -> bool {
    // SAFETY: the contract of this function.
    unsafe {
        e_cache_lock(cache.cast(), E_CACHE_LOCK_WRITE);
        let is_done = guard("all_or_nothing", false, change);
        let action = if is_done {
            E_CACHE_UNLOCK_COMMIT
        } else {
            E_CACHE_UNLOCK_ROLLBACK
        };
        e_cache_unlock(cache.cast(), action);
        is_done
    }
}

/// The time zones with an old name in the text of a row.
fn old_names(text: &str) -> impl Iterator<Item = &str> {
    let names = text.split(";TZID=").skip(1);
    names
        .filter_map(|rest| rest.split([':', ';']).next())
        .filter(|name| jmap_ical::new_zone_name(name).is_some())
}

/// # Safety
///
/// `cache` must be live.
unsafe fn is_known(cache: *mut ECalCache, name: &str) -> bool {
    // SAFETY: the contract of this function, and a valid string.
    unsafe { !e_timezone_cache_get_timezone(cache.cast(), cstring_lossy(name).as_ptr()).is_null() }
}

/// Adds the time zone `name` to `cache`. Returns whether EDS then knows it.
///
/// # Safety
///
/// `cache` must be live.
unsafe fn add(cache: *mut ECalCache, name: &str) -> bool {
    let c_name = cstring_lossy(name);
    // SAFETY: the contract of this function. `Owned` releases each new object, and the cache
    // takes its own reference to the zone.
    unsafe {
        let zone = marshal::time_zone_definition(&c_name, ptr::null_mut()).and_then(|definition| {
            let calendar = Owned::from_raw(i_cal_component_new_vcalendar())?;
            i_cal_component_take_component(calendar.as_ptr(), definition.into_raw());
            Owned::from_raw(i_cal_component_get_timezone(
                calendar.as_ptr(),
                c_name.as_ptr(),
            ))
        });
        if let Some(zone) = zone {
            e_timezone_cache_add_timezone(cache.cast(), zone.as_ptr());
        }
        is_known(cache, name)
    }
}

/// Stores each row that uses one of `names` again, so that EDS calculates its times.
///
/// # Safety
///
/// `cache` must be live.
unsafe fn store_again(cache: *mut ECalCache, names: &BTreeSet<String>) -> bool {
    // SAFETY: the contract of this function.
    unsafe {
        store_changed(cache, |text| {
            let is_old = old_names(text).any(|name| names.contains(name));
            is_old.then(|| text.to_owned())
        })
    }
}

/// Stores the text that `change` gives for a row. The other parts of the row stay.
///
/// # Safety
///
/// `cache` must be live, and `change` must not use it.
pub(crate) unsafe fn store_changed(
    cache: *mut ECalCache,
    change: impl Fn(&str) -> Option<String>,
) -> bool {
    let mut rows = Vec::new();
    // SAFETY: the contract of this function, valid strings, and a component that `Owned` releases.
    unsafe {
        let is_complete = for_each_row(cache, &mut |row| {
            if let Some(text) = change(row.text) {
                let extra = (!row.extra.is_null()).then(|| CStr::from_ptr(row.extra).to_owned());
                rows.push((cstring_lossy(&text), extra, row.flags, row.state));
            }
        });
        is_complete
            && rows.iter().all(|(text, extra, flags, state)| {
                let component = e_cal_component_new_from_string(text.as_ptr());
                let Some(component) = Owned::<ECalComponent>::from_raw(component) else {
                    return false;
                };
                // EDS then keeps a new event new, and a changed one changed.
                let how = if *state == E_OFFLINE_STATE_SYNCED {
                    E_CACHE_IS_ONLINE
                } else {
                    E_CACHE_IS_OFFLINE
                };
                let extra = extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr());
                let (none, error) = (ptr::null_mut(), ptr::null_mut());
                e_cal_cache_put_component(
                    cache,
                    component.as_ptr(),
                    extra,
                    *flags,
                    how,
                    none,
                    error,
                ) != GFALSE
            })
    }
}

/// A row of the cache during a search.
pub(crate) struct Row<'a> {
    pub(crate) text: &'a str,
    extra: *const gchar,
    flags: u32,
    state: EOfflineState,
}

/// Calls `each` for the rows of `cache` that are not deleted. Returns whether it read them all.
///
/// # Safety
///
/// `cache` must be live, and `each` must not use it.
pub(crate) unsafe fn for_each_row(
    cache: *mut ECalCache,
    mut each: &mut dyn FnMut(&Row<'_>),
) -> bool {
    // SAFETY: the contract of this function; `each` outlives the search.
    unsafe {
        let ok = e_cal_cache_search_with_callback(
            cache,
            ptr::null(),
            Some(visit),
            (&raw mut each).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        ok != GFALSE
    }
}

/// An `ECalCacheSearchFunc` that gives each row to the function of [`for_each_row`].
///
/// # Safety
///
/// `object` must be null or a valid string, and `user_data` the pointer from [`for_each_row`].
unsafe extern "C" fn visit(
    _cache: *mut ECalCache,
    _uid: *const gchar,
    _rid: *const gchar,
    _revision: *const gchar,
    object: *const gchar,
    extra: *const gchar,
    flags: u32,
    state: EOfflineState,
    user_data: gpointer,
) -> gboolean {
    guard("visit", GFALSE, || {
        // SAFETY: the contract of this function.
        unsafe {
            let each = &mut *user_data.cast::<&mut dyn FnMut(&Row<'_>)>();
            if let Some(object) = (!object.is_null()).then(|| CStr::from_ptr(object)) {
                each(&Row {
                    text: &object.to_string_lossy(),
                    extra,
                    flags,
                    state,
                });
            }
            GTRUE
        }
    })
}
