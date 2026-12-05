// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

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
    /// We drop a `VALARM` with `ACTION:EMAIL`.
    EmailAlarm,
    /// We drop a `VALARM` with `ACTION:AUDIO`; `ical-rs` reads a display alert.
    AudioAlarm,
    /// `OPT-PARTICIPANT`: we read `attendee` and `optional`, `ical-rs` `optional`.
    OptionalRole,
    /// We keep a custom `VTIMEZONE` in `timeZones`; JSCalendar 2.0 has none.
    CustomTimeZones,
    /// A detached instance states `LOCATION` or `ATTENDEE` lines other than
    /// the series; we keep the series' ones.
    InstanceRestated,
    /// A detached instance leaves out a property the series has; we inherit
    /// it, `ical-rs` removes it.
    InstanceOmitted,
    /// A UTC `UNTIL` on a zone the document does not define: we keep the `Z`.
    UndefinedZoneUntil,
}

/// The kind of difference `found` is, for the case iCalendar `text`.
fn kind_of(found: &Difference, text: &str) -> Option<Known> {
    let member = found.member();
    let (ours, theirs) = (found.ours.as_ref(), found.theirs.as_ref());
    match member.as_str() {
        "links" if without(ours, "size") == theirs.cloned() => Some(Known::LinkSize),
        "alerts" => {
            let extra = extra_entries(ours, theirs)?;
            if extra.iter().all(|alert| alert["action"] == "email") {
                Some(Known::EmailAlarm)
            } else if text.contains("ACTION:AUDIO")
                && extra.iter().all(|alert| alert.get("action").is_none())
            {
                Some(Known::AudioAlarm)
            } else {
                None
            }
        }
        "participants" if attendee_with_optional_dropped(ours) == theirs.cloned() => {
            Some(Known::OptionalRole)
        }
        "timeZones" if theirs.is_none() => Some(Known::CustomTimeZones),
        "recurrenceOverrides/links"
        | "recurrenceOverrides/locations"
        | "recurrenceOverrides/participants"
        | "recurrenceOverrides/virtualLocations" => match theirs {
            None => Some(Known::InstanceOmitted),
            Some(_) if member.ends_with("locations") || member.ends_with("participants") => {
                Some(Known::InstanceRestated)
            }
            Some(_) => None,
        },
        "recurrenceRule"
            if found.path == "recurrenceRule/until"
                && ours
                    .and_then(Value::as_str)
                    .is_some_and(|until| until.ends_with('Z'))
                && !text.contains("BEGIN:VTIMEZONE") =>
        {
            Some(Known::UndefinedZoneUntil)
        }
        _ => None,
    }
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

/// The entries of `theirs` left after taking out each of `ours` once, if all
/// of `ours` are in it.
fn extra_entries(ours: Option<&Value>, theirs: Option<&Value>) -> Option<Vec<Value>> {
    let mut extra = theirs?.as_array()?.clone();
    for entry in ours?.as_array()? {
        let at = extra.iter().position(|their| their == entry)?;
        extra.remove(at);
    }
    Some(extra)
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
        Known::EmailAlarm,
        Known::AudioAlarm,
        Known::OptionalRole,
        Known::CustomTimeZones,
        Known::InstanceRestated,
        Known::InstanceOmitted,
    ]);
    assert_eq!(
        seen, expected,
        "the fixtures no longer show each recorded difference"
    );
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
