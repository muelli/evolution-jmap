// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A cache from a version that did not know the old names of the time zones.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::ptr;

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_IS_ONLINE, E_OFFLINE_STATE_LOCALLY_CREATED,
    E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED, e_cal_cache_remove_component,
};
use glib_sys::GFALSE;
use old_cache::{Calendar, NONE, Remove};

mod common;
#[path = "common/old_cache.rs"]
mod old_cache;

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
