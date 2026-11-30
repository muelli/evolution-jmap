// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cross-checks our iCalendar mapping against `ical-rs`.
//! Feeds every checked-in fixture from `jmap-ical` and mock seed data
//! through our mapping and `ical-rs`.

use std::{fs, path::PathBuf};

#[path = "../src/ical.rs"]
pub mod ical;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../jmap-ical/tests/fixtures")
}

#[test]
fn both_oracles_decode_every_ical_fixture() {
    let mut checked = 0;
    for entry in fs::read_dir(fixtures_dir()).expect("the fixtures directory exists") {
        let path = entry.expect("a readable directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("ics") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).expect("a fixture file reads as UTF-8");

        let our = ical::our_jscalendar(&text)
            .unwrap_or_else(|err| panic!("our mapping rejects fixture {name}: {err}"));
        let their = ical::their_jscalendar(&text)
            .unwrap_or_else(|err| panic!("ical-rs rejects fixture {name}: {err}"));

        assert!(our.is_object(), "our mapping returns an object for {name}");
        assert!(their.is_object(), "ical-rs returns an object for {name}");
        checked += 1;
    }
    assert!(
        checked > 0,
        "the fixtures directory has no .ics file to check"
    );
}

#[test]
fn normalized_fixture_core_properties_match() {
    for entry in fs::read_dir(fixtures_dir()).expect("the fixtures directory exists") {
        let path = entry.expect("a readable directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("ics") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).expect("a fixture file reads as UTF-8");

        let our = ical::our_jscalendar(&text).expect("our mapping parses fixture");
        let their_group = ical::their_jscalendar(&text).expect("ical-rs parses fixture");
        let their_entry = their_group
            .get("entries")
            .and_then(|e| e.as_array())
            .and_then(|arr| arr.first())
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        for field in &[
            "title",
            "description",
            "start",
            "duration",
            "timeZone",
            "priority",
            "status",
            "showWithoutTime",
        ] {
            let our_val = our.get(*field);
            let their_val = their_entry.get(*field);
            assert_eq!(
                our_val, their_val,
                "fixture {name} core property {field} mismatch: our={our_val:?}, their={their_val:?}"
            );
        }

        assert_eq!(
            our.get("keywords"),
            their_entry.get("keywords"),
            "fixture {name} keywords mismatch"
        );
    }
}

#[test]
fn mock_calendar_seed_data_recurrence_and_crosscheck() {
    let mut state = jmap_mock::ServerState::new();
    let account = state.add_account("A1", "alice@example.com");

    let options = jmap_mock::scale::ScaleSeedOptions {
        events: 25,
        mails: 0,
        mailboxes: 0,
        contacts: 0,
    };
    jmap_mock::scale::seed_scale_account(account, &options);

    let mut recurring_count = 0;
    for (_id, event) in account.calendar_events.iter() {
        let ics = jmap_ical::event_to_ical(event);

        // Both oracles must decode the generated iCalendar
        let our_json = ical::our_jscalendar(&ics).unwrap_or_else(|err| {
            panic!(
                "our mapping rejects generated ics for {}: {err}",
                event.title.as_deref().unwrap_or("")
            )
        });
        let their_json = ical::their_jscalendar(&ics).unwrap_or_else(|err| {
            panic!(
                "ical-rs rejects generated ics for {}: {err}",
                event.title.as_deref().unwrap_or("")
            )
        });

        assert!(our_json.is_object());
        assert!(their_json.is_object());

        if event.recurrence_rule.is_some() {
            recurring_count += 1;
            let uid = event.id.as_ref().map(|id| id.as_str()).unwrap_or("event");
            let instances = ical::expand_recurrences(&ics, uid, 2026)
                .unwrap_or_else(|err| panic!("failed to expand recurrence for {uid}: {err}"));
            assert!(!instances.is_empty(), "recurring event {uid} has instances");
        }
    }
    assert!(recurring_count > 0, "mock seed data had recurring events");
}

#[test]
fn recurrence_expansion_matches_over_one_year() {
    for entry in fs::read_dir(fixtures_dir()).expect("the fixtures directory exists") {
        let path = entry.expect("a readable directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("ics") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).expect("a fixture file reads as UTF-8");

        let event = jmap_ical::ical_to_event(&text).expect("our mapping parses fixture");
        let id_str;
        let uid = match &event.id {
            Some(id) => {
                id_str = id.as_str().to_owned();
                &id_str
            }
            None => match event.uid.as_deref() {
                Some(u) => u,
                None => continue,
            },
        };

        // Determine start year from event start
        let start_year = event
            .start
            .as_deref()
            .and_then(|s| s.get(0..4))
            .and_then(|y| y.parse::<i32>().ok())
            .unwrap_or(2026);

        let orig_instances = ical::expand_recurrences(&text, uid, start_year)
            .unwrap_or_else(|err| panic!("failed to expand original {name}: {err}"));

        // Roundtrip to iCalendar through our mapping
        let roundtrip_ics = jmap_ical::event_to_ical(&event);
        let roundtrip_instances = ical::expand_recurrences(&roundtrip_ics, uid, start_year)
            .unwrap_or_else(|err| panic!("failed to expand roundtrip {name}: {err}"));

        assert_eq!(
            orig_instances, roundtrip_instances,
            "recurrence instance count mismatch for {name}"
        );
    }
}
