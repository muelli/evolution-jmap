// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cross-checks our iCalendar mapping against `ical-rs`, over every
//! `jmap-ical` fixture, the mock's seed data and generated events.
//!
//! Both outputs are normalized (`ical::normalize_event`) and compared member
//! by member. Each difference must be one of the [`Known`] kinds, which the
//! cross-check audit records with its verdict; a new kind fails here.

mod common;

use std::collections::BTreeSet;

use jmap_crosscheck::ical::{self, Difference};
use proptest::prelude::*;
use serde_json::Value;

/// The kinds of difference the cross-check audit records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Known {
    /// We read `ATTACH;SIZE` into `Link.size`; `ical-rs` keeps it in `iCalendar`.
    LinkSize,
    /// `OPT-PARTICIPANT`: we read `attendee` and `optional`, `ical-rs` `optional`.
    OptionalRole,
    /// We keep a custom `VTIMEZONE` in `timeZones`; JSCalendar 2.0 has none.
    CustomTimeZones,
    /// A detached instance leaves out a property the series has; we inherit
    /// it, `ical-rs` removes it.
    InstanceOmitted,
    /// A UTC `UNTIL` on a zone the document does not define: we keep the `Z`.
    UndefinedZoneUntil,
    /// `DTSTART` and `DTEND` across a UTC offset change: we give the elapsed
    /// time (RFC 5545 3.3.6), `ical-rs` the difference of the local times.
    ExactDuration,
}

/// The kind of difference `found` is, for the case iCalendar `text`.
fn kind_of(found: &Difference, text: &str) -> Option<Known> {
    let member = found.member();
    let (ours, theirs) = (found.ours.as_ref(), found.theirs.as_ref());
    match member.as_str() {
        "links" if without(ours, "size") == theirs.cloned() => Some(Known::LinkSize),
        "participants" if attendee_with_optional_dropped(ours) == theirs.cloned() => {
            Some(Known::OptionalRole)
        }
        "timeZones" if theirs.is_none() => Some(Known::CustomTimeZones),
        "recurrenceOverrides/links" | "recurrenceOverrides/virtualLocations"
            if theirs.is_none() =>
        {
            Some(Known::InstanceOmitted)
        }
        "recurrenceRule"
            if found.path == "recurrenceRule/until"
                && ours
                    .and_then(Value::as_str)
                    .is_some_and(|until| until.ends_with('Z'))
                && !text.contains("BEGIN:VTIMEZONE") =>
        {
            Some(Known::UndefinedZoneUntil)
        }
        "duration" if differs_by_an_offset_change(ours, theirs, text) => Some(Known::ExactDuration),
        _ => None,
    }
}

/// True if durations `ours` and `theirs` differ by exactly the size of one
/// `TZOFFSETFROM` to `TZOFFSETTO` change in iCalendar `text`.
fn differs_by_an_offset_change(ours: Option<&Value>, theirs: Option<&Value>, text: &str) -> bool {
    let seconds = |value: Option<&Value>| value.and_then(Value::as_str).and_then(duration_seconds);
    let (Some(ours), Some(theirs)) = (seconds(ours), seconds(theirs)) else {
        return false;
    };
    let gap = (ours - theirs).abs();
    gap != 0 && offset_changes(text).contains(&gap)
}

/// The size in seconds of each offset change in the `VTIMEZONE`s of `text`.
fn offset_changes(text: &str) -> BTreeSet<i64> {
    let mut changes = BTreeSet::new();
    let mut from = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("TZOFFSETFROM:") {
            from = offset_seconds(value);
        } else if let Some(value) = line.strip_prefix("TZOFFSETTO:")
            && let (Some(from), Some(to)) = (from, offset_seconds(value))
        {
            changes.insert((to - from).abs());
        }
    }
    changes
}

/// The seconds of a UTC offset such as `+0200` or `-033000`.
fn offset_seconds(value: &str) -> Option<i64> {
    let value = value.trim();
    let (sign, digits) = match value.as_bytes().first()? {
        b'+' => (1, &value[1..]),
        b'-' => (-1, &value[1..]),
        _ => return None,
    };
    let part = |range: std::ops::Range<usize>| {
        digits.get(range).map_or(Some(0), |p| p.parse::<i64>().ok())
    };
    if digits.len() != 4 && digits.len() != 6 {
        return None;
    }
    Some(sign * (part(0..2)? * 3600 + part(2..4)? * 60 + part(4..6)?))
}

/// The seconds of a duration such as `PT4H` or `P1DT30M`, a day as 24 hours.
fn duration_seconds(value: &str) -> Option<i64> {
    let mut total = 0;
    let mut number = String::new();
    let mut in_time = false;
    for c in value.strip_prefix('P')?.chars() {
        match c {
            '0'..='9' => number.push(c),
            'T' if number.is_empty() => in_time = true,
            unit => {
                let n: i64 = number.parse().ok()?;
                number.clear();
                total += n * match (in_time, unit) {
                    (false, 'W') => 7 * 86_400,
                    (false, 'D') => 86_400,
                    (true, 'H') => 3600,
                    (true, 'M') => 60,
                    (true, 'S') => 1,
                    _ => return None,
                };
            }
        }
    }
    number.is_empty().then_some(total)
}

/// Each entry of a list with member `name` removed.
fn without(list: Option<&Value>, name: &str) -> Option<Value> {
    let mut list = list?.clone();
    for entry in list.as_array_mut()? {
        if let Some(entry) = entry.as_object_mut() {
            entry.remove(name);
        }
    }
    Some(list)
}

/// The participant list with `attendee` taken out of every role set that
/// also holds `optional`, sorted again.
fn attendee_with_optional_dropped(list: Option<&Value>) -> Option<Value> {
    let mut entries = list?.as_array()?.clone();
    for participant in &mut entries {
        if let Some(roles) = participant.get_mut("roles").and_then(Value::as_object_mut)
            && roles.contains_key("optional")
        {
            roles.remove("attendee");
        }
    }
    entries.sort_by_key(Value::to_string);
    Some(Value::Array(entries))
}

/// The differences between our normalized event and `ical-rs`'s for `text`.
fn compared(ours: &Value, text: &str) -> Vec<Difference> {
    let theirs = ical::their_event(text).expect("ical-rs reads the case");
    ical::differences(
        &ical::normalize_event(ours),
        &ical::normalize_event(&theirs),
    )
}

/// The known kinds among `found`; panics naming the first unknown one.
fn kinds(case: &str, text: &str, found: &[Difference]) -> BTreeSet<Known> {
    found
        .iter()
        .map(|difference| {
            kind_of(difference, text).unwrap_or_else(|| {
                panic!(
                    "{case}: unrecorded difference at {}: ours {:?}, ical-rs {:?}",
                    difference.path, difference.ours, difference.theirs
                )
            })
        })
        .collect()
}

#[test]
fn both_oracles_decode_every_ical_fixture() {
    let fixtures = ical::fixtures();
    assert!(
        !fixtures.is_empty(),
        "the fixtures directory has no .ics file to check"
    );
    for (name, text) in fixtures {
        let our = ical::our_jscalendar(&text)
            .unwrap_or_else(|err| panic!("our mapping rejects fixture {name}: {err}"));
        let their = ical::their_jscalendar(&text)
            .unwrap_or_else(|err| panic!("ical-rs rejects fixture {name}: {err}"));
        assert!(our.is_object(), "our mapping returns an object for {name}");
        assert!(their.is_object(), "ical-rs returns an object for {name}");
    }
}

#[test]
fn every_fixture_differs_from_ical_rs_only_in_recorded_ways() {
    let mut seen = BTreeSet::new();
    for (name, text) in ical::fixtures() {
        let ours = ical::our_jscalendar(&text).expect("our mapping reads the fixture");
        seen.extend(kinds(&name, &text, &compared(&ours, &text)));
    }
    let expected = BTreeSet::from([
        Known::LinkSize,
        Known::OptionalRole,
        Known::CustomTimeZones,
        Known::InstanceOmitted,
        Known::ExactDuration,
    ]);
    assert_eq!(
        seen, expected,
        "the fixtures no longer show each recorded difference"
    );
}

#[test]
fn only_a_duration_gap_of_one_offset_change_is_recorded() {
    let (_, text) = ical::fixtures()
        .into_iter()
        .find(|(name, _)| name == "dst_transition_spanning_export.ics")
        .expect("the DST fixture exists");
    let duration = |ours: &str, theirs: &str| Difference {
        path: "duration".to_owned(),
        ours: Some(Value::from(ours)),
        theirs: Some(Value::from(theirs)),
    };
    assert_eq!(
        kind_of(&duration("PT4H", "PT3H"), &text),
        Some(Known::ExactDuration)
    );
    assert_eq!(
        kind_of(&duration("PT23H", "P1D"), &text),
        Some(Known::ExactDuration)
    );
    assert_eq!(kind_of(&duration("PT5H", "PT3H"), &text), None);
    assert_eq!(kind_of(&duration("PT4H", "PT3H30M"), &text), None);
    assert_eq!(kind_of(&duration("PT4H", "PT3H"), "BEGIN:VEVENT"), None);
}

#[test]
fn the_mock_seed_events_read_back_by_ical_rs_as_we_wrote_them() {
    let events = ical::seed_events();
    assert!(
        events
            .iter()
            .any(|event| event.recurrence_overrides.is_some())
    );
    for event in events {
        let text = jmap_ical::event_to_ical(&event);
        let ours = serde_json::to_value(&event).unwrap();
        let name = event.title.clone().unwrap_or_default();
        let found = compared(&ours, &text);
        assert!(found.is_empty(), "seed event {name}: {found:?}");
    }
}

#[test]
fn ical_rs_places_each_seed_series_at_as_many_instants_as_its_count() {
    let mut recurring = 0;
    for event in ical::seed_events() {
        let Some(rule) = &event.recurrence_rule else {
            continue;
        };
        recurring += 1;
        let text = jmap_ical::event_to_ical(&event);
        let uid = event.id.as_ref().unwrap().as_str();
        let (from, until) = ical::year_window(event.start.as_deref().unwrap()).unwrap();
        let instants = ical::their_instants(&text, uid, from, until).unwrap();
        let count = usize::try_from(rule.count.expect("the seed rules have a count")).unwrap();
        assert_eq!(instants.len(), count, "seed event {uid}");
    }
    assert!(recurring > 0, "mock seed data had recurring events");
}

#[test]
fn a_years_recurrence_of_each_fixture_survives_our_round_trip() {
    for (name, text) in ical::fixtures() {
        let event = jmap_ical::ical_to_event(&text).expect("our mapping reads the fixture");
        let uid = event.id.as_ref().expect("each fixture has a UID").as_str();
        let (from, until) = ical::year_window(event.start.as_deref().unwrap()).unwrap();
        let theirs = ical::their_instants(&text, uid, from, until).unwrap();
        let rendered = jmap_ical::event_to_ical(&event);
        let ours = ical::their_instants(&rendered, uid, from, until).unwrap();
        assert!(!theirs.is_empty(), "{name} has instances");
        assert_eq!(
            ours, theirs,
            "{name}: ical-rs places our rendering elsewhere"
        );
    }
}

proptest! {
    #[test]
    fn generated_events_differ_from_ical_rs_only_in_recorded_ways(text in common::generate::arb_vcalendar()) {
        let event = jmap_ical::ical_to_event(&text).expect("our mapping reads a generated event");
        let ours = serde_json::to_value(&event).unwrap();
        let seen = kinds("generated event", &text, &compared(&ours, &text));
        let undefined_zone = BTreeSet::from([Known::UndefinedZoneUntil]);
        prop_assert!(seen.is_empty() || seen == undefined_zone, "{}", text);

        let uid = event.id.as_ref().unwrap().as_str();
        let (from, until) = ical::year_window(event.start.as_deref().unwrap()).unwrap();
        let theirs = ical::their_instants(&text, uid, from, until).unwrap();
        let rendered = jmap_ical::event_to_ical(&event);
        let ours = ical::their_instants(&rendered, uid, from, until).unwrap();
        if seen.is_empty() {
            prop_assert_eq!(ours, theirs, "{}", text);
        } else {
            // A rule whose end we cannot state is not written: the series is its start alone.
            prop_assert_eq!(ours.len(), 1, "{}", text);
        }
    }
}
