// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A cache from a version that did not know the old names of the time zones.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_IS_ONLINE, E_OFFLINE_STATE_LOCALLY_CREATED,
    E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED, E_SOURCE_EXTENSION_CALENDAR,
    ECacheOfflineFlag, ECalCache, ECalMetaBackend, EOfflineState, I_CAL_VEVENT_COMPONENT,
    e_cache_get_filename, e_cal_cache_get_component_custom_flags, e_cal_cache_get_component_extra,
    e_cal_cache_get_offline_state, e_cal_cache_put_component, e_cal_cache_remove_component,
    e_cal_cache_search_ids, e_cal_component_id_free, e_cal_component_id_get_rid,
    e_cal_component_id_get_uid, e_cal_component_new_from_string, e_cal_meta_backend_ref_cache,
    e_source_get_extension, e_timezone_cache_get_timezone,
};
use glib_sys::{GFALSE, GTRUE, g_free, g_slist_free_full};
use gobject_sys::{g_object_new, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;

mod common;

const NONE: *mut gio_sys::GCancellable = ptr::null_mut();

/// A calendar whose cache is where EDS puts it, so a second one with the same name reads it.
struct Calendar {
    raw: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    _source: OwnedSource,
}

impl Calendar {
    fn open(name: &str) -> Self {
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
                ptr::null::<std::ffi::c_void>(),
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
    fn put(&self, event: &str, extra: &str, flags: u32, how: ECacheOfflineFlag) {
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

    fn knows(&self, zone: &CStr) -> bool {
        // SAFETY: a live cache, which keeps the zone.
        unsafe { !e_timezone_cache_get_timezone(self.cache.cast(), zone.as_ptr()).is_null() }
    }

    /// The offline state, the custom flags and the extra of each event between two times in UTC.
    fn between(&self, from: &str, to: &str) -> BTreeMap<String, (EOfflineState, u32, String)> {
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

    fn file(&self) -> PathBuf {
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

/// Removes the cache of a calendar.
struct Remove(PathBuf);

impl Drop for Remove {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const CALCUTTA: &CStr = c"Asia/Calcutta";

/// Without the time zone, EDS reads 23:30 in India as 23:30 UTC. The event is then not in the
/// day that the user looks at.
#[test]
fn an_event_of_an_older_version_gets_its_time_zone_at_the_start() {
    let name = format!("jmap-cal-old-zone-names-{}", std::process::id());
    let old = Calendar::open(&name);
    let _remove = Remove(old.file().parent().unwrap().to_owned());
    if has_old_names() {
        eprintln!("this system has the old names, so EDS knows them");
        return;
    }
    let event = |uid: &str, more: &str| {
        format!(
            "UID:{uid}\r\nDTSTART;TZID=Asia/Calcutta:20270105T233000\r\nDURATION:PT15M\r\n{more}"
        )
    };
    old.put(&event("synced", ""), "A", 3, E_CACHE_IS_ONLINE);
    old.put(&event("changed", ""), "B", 0, E_CACHE_IS_ONLINE);
    old.put(
        &event("changed", "SUMMARY:New\r\n"),
        "B2",
        5,
        E_CACHE_IS_OFFLINE,
    );
    old.put(&event("new", ""), "", 0, E_CACHE_IS_OFFLINE);
    let id = "RECURRENCE-ID;TZID=Asia/Calcutta:20270105T100000\r\n";
    old.put(&event("series", id), "C", 0, E_CACHE_IS_ONLINE);
    old.put(&event("deleted", ""), "D", 0, E_CACHE_IS_ONLINE);
    let deleted = c"deleted".as_ptr();
    let (flag, error) = (E_CACHE_IS_OFFLINE, ptr::null_mut());
    // SAFETY: a live cache and valid strings.
    let ok = unsafe {
        e_cal_cache_remove_component(old.cache, deleted, ptr::null(), 0, flag, NONE, error)
    };
    assert_ne!(ok, GFALSE);
    let (from, to) = ("20270105T180000Z", "20270105T183000Z");
    assert!(!old.knows(CALCUTTA));
    assert_eq!(old.between(from, to), BTreeMap::new());
    drop(old);

    let new = Calendar::open(&name);
    assert!(new.knows(CALCUTTA));
    let row = |state, flags, extra: &str| (state, flags, extra.to_owned());
    let expected = [
        ("synced", row(E_OFFLINE_STATE_SYNCED, 3, "A")),
        ("changed", row(E_OFFLINE_STATE_LOCALLY_MODIFIED, 5, "B2")),
        ("new", row(E_OFFLINE_STATE_LOCALLY_CREATED, 0, "")),
        ("series20270105T100000", row(E_OFFLINE_STATE_SYNCED, 0, "C")),
    ];
    let expected = expected.map(|(id, row)| (id.to_owned(), row));
    assert_eq!(new.between(from, to), BTreeMap::from(expected));
}

/// Whether the system has the files of the old names.
fn has_old_names() -> bool {
    std::path::Path::new("/usr/share/zoneinfo/Asia/Calcutta").exists()
}
