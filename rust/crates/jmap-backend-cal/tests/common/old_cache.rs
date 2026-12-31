// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A calendar whose cache an older version of the backend wrote.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr;

use eds_sys::{
    E_SOURCE_EXTENSION_CALENDAR, ECacheOfflineFlag, ECalCache, ECalMetaBackend, EOfflineState,
    I_CAL_VEVENT_COMPONENT, e_cache_get_filename, e_cal_cache_get_component_custom_flags,
    e_cal_cache_get_component_extra, e_cal_cache_get_offline_state, e_cal_cache_put_component,
    e_cal_cache_search_ids, e_cal_cache_search_with_callback, e_cal_component_id_free,
    e_cal_component_id_get_rid, e_cal_component_id_get_uid, e_cal_component_new_from_string,
    e_cal_meta_backend_ref_cache, e_source_get_extension, e_timezone_cache_get_timezone,
};
use glib_sys::{GTRUE, g_free, g_slist_free_full};
use gobject_sys::{g_object_new, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;

pub const NONE: *mut gio_sys::GCancellable = ptr::null_mut();

/// A calendar whose cache is where EDS puts it, so a second one with the same name reads it.
pub struct Calendar {
    raw: *mut ECalMetaBackend,
    pub cache: *mut ECalCache,
    _source: OwnedSource,
}

impl Calendar {
    pub fn open(name: &str) -> Self {
        let source = OwnedSource::new(name);
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: a live source, a registered type with its construct properties, and a NULL
        // terminator. `ref_cache` gives a reference that `drop` releases.
        unsafe {
            let _ = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            let raw = g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                c"kind".as_ptr(),
                I_CAL_VEVENT_COMPONENT,
                ptr::null::<c_void>(),
            )
            .cast::<ECalMetaBackend>();
            let cache = e_cal_meta_backend_ref_cache(raw);
            assert!(!cache.is_null(), "no cache");
            Self {
                raw,
                cache,
                _source: source,
            }
        }
    }

    /// Stores a row as the older version did: EDS gets no definition of the time zone.
    pub fn put(&self, event: &str, extra: &str, flags: u32, how: ECacheOfflineFlag) {
        let event = CString::new(format!("BEGIN:VEVENT\r\n{event}END:VEVENT\r\n")).unwrap();
        let extra = CString::new(extra).unwrap();
        // SAFETY: a live cache and valid strings; the component is released once.
        unsafe {
            let component = e_cal_component_new_from_string(event.as_ptr());
            assert!(!component.is_null());
            let (cache, extra) = (self.cache, extra.as_ptr());
            let error = ptr::null_mut();
            let ok = e_cal_cache_put_component(cache, component, extra, flags, how, NONE, error);
            assert_eq!(ok, GTRUE);
            g_object_unref(component.cast());
        }
    }

    pub fn knows(&self, zone: &CStr) -> bool {
        // SAFETY: a live cache, which keeps the zone.
        unsafe { !e_timezone_cache_get_timezone(self.cache.cast(), zone.as_ptr()).is_null() }
    }

    /// The offline state, the custom flags and the extra of each event between two times in UTC.
    pub fn between(&self, from: &str, to: &str) -> BTreeMap<String, (EOfflineState, u32, String)> {
        let query = format!("(occur-in-time-range? (make-time \"{from}\") (make-time \"{to}\"))");
        let query = CString::new(query).unwrap();
        let mut found = BTreeMap::new();
        // SAFETY: a live cache and valid strings; each result is released once.
        unsafe {
            let (cache, error) = (self.cache, ptr::null_mut());
            let mut ids = ptr::null_mut();
            let ok = e_cal_cache_search_ids(cache, query.as_ptr(), &mut ids, NONE, error);
            assert_eq!(ok, GTRUE);
            let mut link = ids;
            while !link.is_null() {
                let id = (*link).data.cast();
                let (uid, rid) = (
                    e_cal_component_id_get_uid(id),
                    e_cal_component_id_get_rid(id),
                );
                let state = e_cal_cache_get_offline_state(cache, uid, rid, NONE, error);
                let (mut flags, mut extra) = (0, ptr::null_mut());
                e_cal_cache_get_component_custom_flags(cache, uid, rid, &mut flags, NONE, error);
                e_cal_cache_get_component_extra(cache, uid, rid, &mut extra, NONE, error);
                let row = (state, flags, read_string(extra).unwrap_or_default());
                g_free(extra.cast());
                let rid = read_string(rid).unwrap_or_default();
                found.insert(format!("{}{rid}", read_string(uid).unwrap()), row);
                link = (*link).next;
            }
            g_slist_free_full(ids, Some(e_cal_component_id_free));
        }
        found
    }

    /// The text of each event, by its `UID`.
    pub fn texts(&self) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        // SAFETY: a live cache, and `found` outlives the search.
        let ok = unsafe {
            e_cal_cache_search_with_callback(
                self.cache,
                ptr::null(),
                Some(take_text),
                (&raw mut found).cast(),
                NONE,
                ptr::null_mut(),
            )
        };
        assert_eq!(ok, GTRUE);
        found
    }

    pub fn file(&self) -> PathBuf {
        // SAFETY: a live cache, which owns the name.
        unsafe { read_string(e_cache_get_filename(self.cache.cast())) }
            .unwrap()
            .into()
    }
}

impl Drop for Calendar {
    fn drop(&mut self) {
        // SAFETY: the two references of `open`.
        unsafe {
            g_object_unref(self.cache.cast());
            g_object_unref(self.raw.cast());
        }
    }
}

/// Adds a row to the map in `user_data`.
unsafe extern "C" fn take_text(
    _cache: *mut ECalCache,
    uid: *const c_char,
    _rid: *const c_char,
    _revision: *const c_char,
    object: *const c_char,
    _extra: *const c_char,
    _flags: u32,
    _state: EOfflineState,
    user_data: *mut c_void,
) -> i32 {
    // SAFETY: the map and the valid strings of the search in `texts`.
    unsafe {
        let found = &mut *user_data.cast::<BTreeMap<String, String>>();
        found.insert(read_string(uid).unwrap(), read_string(object).unwrap());
    }
    GTRUE
}

/// Removes the cache of a calendar.
pub struct Remove(pub PathBuf);

impl Drop for Remove {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
