// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A cache from a version that stored an event with so many occurrences that EDS stops.

use std::collections::BTreeMap;

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_IS_ONLINE, E_OFFLINE_STATE_LOCALLY_CREATED,
    E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED,
};
use old_cache::{Calendar, Remove};

mod common;
#[path = "common/old_cache.rs"]
mod old_cache;

/// EDS stores each of these rules in a short time, but a view of the calendar then never ends.
#[test]
fn an_event_of_an_older_version_loses_a_rule_that_stops_the_calendar() {
    let name = format!("jmap-cal-large-rules-{}", std::process::id());
    let old = Calendar::open(&name);
    let _remove = Remove(old.file().parent().unwrap().to_owned());
    let event = |uid: &str, rule: &str| {
        format!("UID:{uid}\r\nDTSTART:20270105T100000Z\r\nDURATION:PT15M\r\n{rule}")
    };
    let secondly = "RRULE:FREQ=SECONDLY\r\n";
    let never = "RRULE:FREQ=MINUTELY;BYMONTH=2;BYMONTHDAY=30\r\n";
    let daily = "RRULE:FREQ=DAILY;COUNT=5\r\n";
    old.put(&event("synced", secondly), "A", 3, E_CACHE_IS_ONLINE);
    old.put(&event("changed", daily), "B", 0, E_CACHE_IS_ONLINE);
    old.put(&event("changed", never), "B2", 5, E_CACHE_IS_OFFLINE);
    old.put(&event("new", secondly), "", 0, E_CACHE_IS_OFFLINE);
    old.put(&event("usual", daily), "C", 0, E_CACHE_IS_ONLINE);
    let usual = old.texts().remove("usual");
    drop(old);

    let new = Calendar::open(&name);
    let mut texts = new.texts();
    assert_eq!(texts.remove("usual"), usual);
    assert_eq!(texts.len(), 3, "{texts:?}");
    // A search in time would not end with one of the rules.
    for (uid, text) in &texts {
        assert!(!text.contains("RRULE"), "{uid}: {text}");
        assert!(text.contains("DTSTART:20270105T100000Z"), "{uid}: {text}");
    }
    let row = |state, flags, extra: &str| (state, flags, extra.to_owned());
    let expected = [
        ("synced", row(E_OFFLINE_STATE_SYNCED, 3, "A")),
        ("changed", row(E_OFFLINE_STATE_LOCALLY_MODIFIED, 5, "B2")),
        ("new", row(E_OFFLINE_STATE_LOCALLY_CREATED, 0, "")),
        ("usual", row(E_OFFLINE_STATE_SYNCED, 0, "C")),
    ];
    let expected = expected.map(|(uid, row)| (uid.to_owned(), row));
    let day = new.between("20270105T100000Z", "20270105T101000Z");
    assert_eq!(day, BTreeMap::from(expected));
    let next_day = new.between("20270106T100000Z", "20270106T101000Z");
    let only_the_series =
        BTreeMap::from([("usual".to_owned(), row(E_OFFLINE_STATE_SYNCED, 0, "C"))]);
    assert_eq!(next_day, only_the_series);
}
