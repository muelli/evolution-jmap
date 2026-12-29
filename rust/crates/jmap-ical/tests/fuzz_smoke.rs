// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Smoke and regression tests for roundtrip fuzzer.
//!
//! Asserts that parsing hostile streams never panics.
//! Verifies multi-stage fixed point stability (docs/ICAL-MAPPING.md Section 6).

use jmap_ical::{event_to_ical, ical_to_event};

#[test]
fn hostile_ical_bytes_never_panic() {
    let hostile_inputs: &[&str] = &[
        "",
        "BEGIN:VCALENDAR",
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n",
        "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
        "NOT ICAL DATA AT ALL",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nDTSTART:INVALID\r\nEND:VEVENT\r\nEND:VCALENDAR",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nRRULE:FREQ=SECONDLY;COUNT=-5\r\nEND:VEVENT\r\nEND:VCALENDAR",
    ];

    for input in hostile_inputs {
        if let Ok(event1) = ical_to_event(input) {
            let ical2 = event_to_ical(&event1);
            if let Ok(event2) = ical_to_event(&ical2) {
                let ical3 = event_to_ical(&event2);
                assert_eq!(ical2, ical3);
            }
        }
    }
}

#[test]
fn fixture_seeds_reach_fixed_point_stability() {
    let fixtures: &[&str] = &[
        include_str!("fixtures/apple_calendar_export.ics"),
        include_str!("fixtures/evolution_calendar_export.ics"),
        include_str!("fixtures/google_calendar_export.ics"),
        include_str!("fixtures/nextcloud_calendar_export.ics"),
        include_str!("fixtures/thunderbird_calendar_export.ics"),
    ];

    for ics in fixtures {
        let event1 = ical_to_event(ics).expect("Pass 1 import succeeds on fixture");
        let ical2 = event_to_ical(&event1);
        let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
        let ical3 = event_to_ical(&event2);
        let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

        assert_eq!(
            ical2, ical3,
            "Export_2 and Export_3 must be byte-identical fixed point"
        );
        assert_eq!(
            event2, event3,
            "Event_2 and Event_3 must be identical fixed point"
        );
    }
}

#[test]
fn duration_with_leading_zeros_reaches_fixed_point_stability() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:test-leading-zero\r\nDTSTART:20261012T093000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=X-CUSTOM:-PT07M\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event1 = ical_to_event(ics).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn unmappable_rrule_frequency_reaches_fixed_point_stability() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:test-rrule-freq\r\nDTSTART:20261012T093000Z\r\nRRULE:FREQ=FICE\\\\,TTENDEE\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event1 = ical_to_event(ics).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn zero_duration_trigger_with_custom_param_reaches_fixed_point_stability() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:test-zero-dur\r\nDTSTART:20261012T093000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=X-CUSTOM:-PT0H\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event1 = ical_to_event(ics).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn data_uri_in_conference_or_attach_reaches_fixed_point_stability() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:test-data-uri-conference\r\nDTSTART:20261110T000000Z\r\nCONFERENCE;VALUE=-CALDAV-CTAG:data:,ctag-42\r\nATTACH;VALUE=-CUSTOM:data:text/plain,hello\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event1 = ical_to_event(ics).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn raw_backslashes_in_uri_reaches_fixed_point_stability() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:test-backslash-uri\r\nDTSTART:20261110T000000Z\r\nORGANIZER;CN=\"Release Lead\":mailto:release-lead@gnome\\\\\\\\.example\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event1 = ical_to_event(ics).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn control_characters_in_uri_reaches_fixed_point_stability() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:test-control-char-uri\r\nDTSTART:20261110T000000Z\r\nORGANIZER;CN=\"Prof. Alicia Vaenc\":mailto:alicia.v\x17ance@example.com\r\nATTENDEE;CN=\"Prof. Alicia Vance\":mailto:alicia.vance@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event1 = ical_to_event(ics).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn categories_with_tabs_or_whitespace_reaches_fixed_point_stability() {
    let bytes: &[u8] = &[
        66, 69, 71, 73, 78, 58, 86, 67, 65, 76, 69, 78, 68, 65, 82, 10, 80, 82, 79, 68, 73, 68, 58,
        45, 47, 47, 0, 0, 0, 0, 0, 63, 97, 32, 67, 97, 108, 101, 110, 100, 78, 69, 10, 66, 69, 71,
        73, 78, 58, 86, 69, 86, 69, 78, 84, 10, 85, 73, 68, 58, 100, 67, 76, 65, 83, 58, 48, 10,
        67, 65, 84, 69, 71, 79, 82, 73, 69, 83, 58, 58, 107, 105, 110, 100, 9, 9, 9, 9, 9, 9, 9, 9,
        9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9,
        9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 65, 82, 77,
        10, 88, 1, 0, 0, 32, 78, 69, 82, 65, 84, 73, 79, 78, 58, 53, 10, 69, 78, 68, 58, 86, 69,
        86, 69, 78, 84, 10, 69, 78, 68, 58, 86, 67, 65, 76, 69, 78, 68, 65, 82, 10,
    ];
    let text = std::str::from_utf8(bytes).expect("Valid UTF-8");
    let event1 = ical_to_event(text).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn trigger_duration_without_time_prefix_reaches_fixed_point_stability() {
    let ical = "BEGIN:VCALENDAR\n\
VERSION:2.0\n\
PRODID:-//evolution-jmap//Differential Harness Custom Timezone Fixture//EN\n\
CALSCALE:GREGORIAN\n\
BEGIN:VEVENT\n\
UID:custom-tz-sync-2026-c001\n\
DTSTAMP:20260928T120000Z\n\
DTSTART:20261015T140000Z\n\
SUMMARY:Technical Sync\n\
BEGIN:VALARM\n\
ACTION:DISPLAY\n\
TRIGGER;VALUE=DURATIONT:-P15M\n\
DESCRIPTION:Reminder\n\
END:VALARM\n\
END:VEVENT\n\
END:VCALENDAR\n";
    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn participant_cn_with_trailing_tab_reaches_fixed_point_stability() {
    let ical = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//evolution-jmap//Differential Harness DST Spanning Fixture//EN\r\n\
BEGIN:VEVENT\r\n\
UID:dst-transition-spanning-2026-c001\r\n\
DTSTART:20261025T010000\r\n\
SUMMARY:Overnight Database\r\n\
ORGANIZER;CN=\"Art       \t\":mailto:arthur.dent@earth.example\r\n\
ATTENDEE;CN=Art\t;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT:mailto:arthur.dent@earth.example\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn tzid_with_tabs_reaches_fixed_point_stability() {
    let ical = format!(
        "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//evolution-jmap//Differential Harness Fixture//EN\r\n\
BEGIN:VEVENT\r\n\
UID:tzid-tabs-c001\r\n\
DTSTART;TZID=America/N{}ew_York:20260915T100000\r\n\
SUMMARY:TZID with tabs\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n",
        "\t".repeat(74)
    );
    let event1 = ical_to_event(&ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn fuzz_ical_roundtrip_extended_helpers_never_panic() {
    let test_inputs: &[&str] = &[
        include_str!("fixtures/apple_calendar_export.ics"),
        include_str!("fixtures/evolution_calendar_export.ics"),
        "NOT ICAL DATA AT ALL",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:sample-tz\r\nDTSTART;TZID=/custom/zone:20261108T100000\r\nRRULE:FREQ=DAILY;UNTIL=20261115T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        r#"{"@type":"Event","uid":"fuzz-json-event","title":"Fuzz JSON Event","start":"2026-11-16T12:00:00","timeZone":"UTC"}"#,
    ];

    for text in test_inputs {
        let _ = jmap_ical::unique_tzid_to_iana(text);
        let _ = jmap_ical::windows_time_zone_to_iana(text);
        let _ = jmap_ical::resolve_canonical_time_zone(text);
        let _ = jmap_ical::names_time_zone(text);
        let _ = jmap_ical::free_busy_type(text);
        let _ = jmap_ical::freebusy::mailto(text);

        let date = jmap_proto::state::UtcDate::new(*text);
        let _ = jmap_ical::freebusy::instant(&date);
        let period = jmap_proto::principals::BusyPeriod::new(date.clone(), date.clone(), *text);
        let _ = jmap_ical::busy_periods_to_vfreebusy(text, &date, &date, &[period]);

        let true_val = serde_json::Value::Bool(true);
        let false_val = serde_json::Value::Bool(false);
        let str_val = serde_json::Value::String(text.to_string());
        let _ = jmap_ical::maps_keyword(text, &true_val);
        let _ = jmap_ical::maps_keyword(text, &false_val);
        let _ = jmap_ical::maps_keyword(text, &str_val);

        if let Ok(event1) = ical_to_event(text) {
            let _ = jmap_ical::scheduling_ical(&event1, "REQUEST", None);
            let _ = jmap_ical::scheduling_ical(&event1, "REPLY", None);
            let _ = jmap_ical::scheduling_ical(&event1, "CANCEL", None);
            let _ = jmap_ical::scheduling_ical(&event1, text, None);
            if let Some(ref overrides) = event1.recurrence_overrides {
                for recurrence_id in overrides.keys() {
                    let _ = jmap_ical::scheduling_ical(&event1, "REQUEST", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event1, "REPLY", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event1, "CANCEL", Some(recurrence_id));
                }
            }
            let _ = jmap_ical::maps_alerts(&event1);
            let _ = jmap_ical::maps_time_zone(&event1);

            if let Some(ref keywords) = event1.keywords {
                for (key, val) in keywords {
                    let _ = jmap_ical::maps_keyword(key, val);
                }
            }

            if let Some(ref tzid) = event1.time_zone {
                let _ = jmap_ical::unique_tzid_to_iana(tzid);
                let _ = jmap_ical::windows_time_zone_to_iana(tzid);
                let _ = jmap_ical::resolve_canonical_time_zone(tzid);
                let _ = jmap_ical::time_zone_definition(&event1, tzid);
                let _ = jmap_ical::names_time_zone(tzid);
                let _ = jmap_ical::defines_time_zone(&event1, tzid);
            }

            if let Some(ref rule) = event1.recurrence_rule {
                let _ = jmap_ical::unstateable_until(rule);
                let _ = jmap_ical::maps_recurrence_rule(rule);
            }

            if let Some(ref locations) = event1.locations {
                let _ = jmap_ical::maps_locations(locations);
            }

            if let Some(ref vlocations) = event1.virtual_locations {
                let _ = jmap_ical::maps_virtual_locations(vlocations);
            }

            if let Some(ref overrides) = event1.recurrence_overrides {
                for (recurrence_id, patch) in overrides {
                    let _ = jmap_ical::maps_recurrence_override(&event1, recurrence_id, patch);
                    let _ = jmap_ical::sends_recurrence_override(&event1, recurrence_id, patch);
                }
            }

            let mut pruned = event1.clone();
            jmap_ical::prune_time_zones(&mut pruned);
            let _ = event_to_ical(&pruned);
        }

        if let Ok(event_json) = serde_json::from_str::<jmap_proto::calendars::CalendarEvent>(text) {
            let ical1 = event_to_ical(&event_json);
            if let Ok(event2) = ical_to_event(&ical1) {
                let ical2 = event_to_ical(&event2);
                if let Ok(event3) = ical_to_event(&ical2) {
                    let ical3 = event_to_ical(&event3);
                    assert_eq!(
                        ical2, ical3,
                        "Export_2 and Export_3 must be identical fixed point from JSON event"
                    );
                    assert_eq!(
                        event2, event3,
                        "Event_2 and Event_3 must be identical fixed point from JSON event"
                    );
                }
            }

            let _ = jmap_ical::scheduling_ical(&event_json, "REQUEST", None);
            let _ = jmap_ical::scheduling_ical(&event_json, "REPLY", None);
            let _ = jmap_ical::scheduling_ical(&event_json, "CANCEL", None);
            let _ = jmap_ical::scheduling_ical(&event_json, text, None);
            if let Some(ref overrides) = event_json.recurrence_overrides {
                for recurrence_id in overrides.keys() {
                    let _ = jmap_ical::scheduling_ical(&event_json, "REQUEST", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event_json, "REPLY", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event_json, "CANCEL", Some(recurrence_id));
                }
            }

            let _ = jmap_ical::maps_alerts(&event_json);
            let _ = jmap_ical::maps_time_zone(&event_json);

            if let Some(ref keywords) = event_json.keywords {
                for (key, val) in keywords {
                    let _ = jmap_ical::maps_keyword(key, val);
                }
            }

            if let Some(ref tzid) = event_json.time_zone {
                let _ = jmap_ical::unique_tzid_to_iana(tzid);
                let _ = jmap_ical::windows_time_zone_to_iana(tzid);
                let _ = jmap_ical::resolve_canonical_time_zone(tzid);
                let _ = jmap_ical::time_zone_definition(&event_json, tzid);
                let _ = jmap_ical::names_time_zone(tzid);
                let _ = jmap_ical::defines_time_zone(&event_json, tzid);
            }

            if let Some(ref rule) = event_json.recurrence_rule {
                let _ = jmap_ical::unstateable_until(rule);
                let _ = jmap_ical::maps_recurrence_rule(rule);
            }

            if let Some(ref locations) = event_json.locations {
                let _ = jmap_ical::maps_locations(locations);
            }

            if let Some(ref vlocations) = event_json.virtual_locations {
                let _ = jmap_ical::maps_virtual_locations(vlocations);
            }

            if let Some(ref overrides) = event_json.recurrence_overrides {
                for (recurrence_id, patch) in overrides {
                    let _ = jmap_ical::maps_recurrence_override(&event_json, recurrence_id, patch);
                    let _ = jmap_ical::sends_recurrence_override(&event_json, recurrence_id, patch);
                }
            }

            let mut pruned = event_json.clone();
            jmap_ical::prune_time_zones(&mut pruned);
            let _ = event_to_ical(&pruned);
        }
    }
}

#[test]
fn fuzz_ical_import_extended_helpers_never_panic() {
    let test_inputs: &[&str] = &[
        include_str!("fixtures/apple_calendar_export.ics"),
        include_str!("fixtures/evolution_calendar_export.ics"),
        "NOT ICAL DATA AT ALL",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:sample-tz\r\nDTSTART;TZID=/custom/zone:20261108T100000\r\nRRULE:FREQ=DAILY;UNTIL=20261115T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        r#"{"@type":"CalendarEvent","uid":"fuzz-json-test","start":"2026-11-16T12:00:00","timeZone":"America/New_York","title":"Fuzz JSON Event"}"#,
    ];

    for text in test_inputs {
        let _ = jmap_ical::unique_tzid_to_iana(text);
        let _ = jmap_ical::windows_time_zone_to_iana(text);
        let _ = jmap_ical::resolve_canonical_time_zone(text);
        let _ = jmap_ical::names_time_zone(text);
        let _ = jmap_ical::free_busy_type(text);
        let _ = jmap_ical::freebusy::mailto(text);

        let date = jmap_proto::state::UtcDate::new(*text);
        let _ = jmap_ical::freebusy::instant(&date);
        let period = jmap_proto::principals::BusyPeriod::new(date.clone(), date.clone(), *text);
        let _ = jmap_ical::busy_periods_to_vfreebusy(text, &date, &date, &[period]);

        let true_val = serde_json::Value::Bool(true);
        let false_val = serde_json::Value::Bool(false);
        let str_val = serde_json::Value::String(text.to_string());
        let _ = jmap_ical::maps_keyword(text, &true_val);
        let _ = jmap_ical::maps_keyword(text, &false_val);
        let _ = jmap_ical::maps_keyword(text, &str_val);

        let _ = jmap_ical::event::to_utc_date_time(text);
        let _ = jmap_ical::event::from_utc_date_time(text);
        let _ = jmap_ical::event::to_ical_date_time(text);
        let _ = jmap_ical::event::to_local_date_time(text);
        let _ = jmap_ical::event::offset_seconds(text);
        let _ = jmap_ical::event::at_offset(text, "+00:00");
        let _ = jmap_ical::event::at_offset(text, text);
        let _ = jmap_ical::event::from_offset(text, "+00:00");
        let _ = jmap_ical::event::from_offset(text, text);
        let _ = jmap_ical::event::rrule_entry(text);
        let _ = jmap_ical::event::rrule_to_rule(text, jmap_ical::event::Ends::At("+00:00"));
        let _ = jmap_ical::event::rrule_to_rule(text, jmap_ical::event::Ends::At(text));
        let _ = jmap_ical::event::make_entry(text, text);
        let _ = jmap_ical::event::make_uri_entry(text, text);
        let _ = jmap_ical::event::stated_duration(text);
        let _ = jmap_ical::event::period_length(text, text);
        let _ = jmap_ical::event::instant(text);
        let _ = jmap_ical::event::normalize_keyword(text);
        let _ = jmap_ical::event::utc_offset(text);
        let _ = jmap_ical::event::to_nday(text);
        let _ = jmap_ical::event::to_month_day(text);
        let _ = jmap_ical::event::to_time_of_day(text);
        let _ = jmap_ical::event::names_a_uri(text);
        let _ = jmap_ical::event::restricted_name(text);
        let _ = jmap_ical::event::fetched_locally(text);
        let _ = jmap_ical::event::is_data_uri(text);
        let _ = jmap_ical::event::at_midnight(text);
        let _ = jmap_ical::event::whole_days(text);
        let _ = jmap_ical::event::is_utc(text);
        let _ = jmap_ical::event::date_time_digits(text);
        let _ = jmap_ical::event::moved(text, 0);
        let _ = jmap_ical::event::moved(text, 3600);
        let _ = jmap_ical::event::moved(text, -3600);

        if let Ok(event) = ical_to_event(text) {
            let ical2 = event_to_ical(&event);
            let _ = ical_to_event(&ical2);

            let _ = jmap_ical::scheduling_ical(&event, "REQUEST", None);
            let _ = jmap_ical::scheduling_ical(&event, "REPLY", None);
            let _ = jmap_ical::scheduling_ical(&event, "CANCEL", None);
            let _ = jmap_ical::scheduling_ical(&event, text, None);
            if let Some(ref overrides) = event.recurrence_overrides {
                for recurrence_id in overrides.keys() {
                    let _ = jmap_ical::scheduling_ical(&event, "REQUEST", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event, "REPLY", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event, "CANCEL", Some(recurrence_id));
                }
            }

            let _ = jmap_ical::maps_alerts(&event);
            let _ = jmap_ical::maps_time_zone(&event);

            if let Some(ref keywords) = event.keywords {
                for (key, val) in keywords {
                    let _ = jmap_ical::maps_keyword(key, val);
                }
            }

            if let Some(ref tzid) = event.time_zone {
                let _ = jmap_ical::unique_tzid_to_iana(tzid);
                let _ = jmap_ical::windows_time_zone_to_iana(tzid);
                let _ = jmap_ical::resolve_canonical_time_zone(tzid);
                let _ = jmap_ical::time_zone_definition(&event, tzid);
                let _ = jmap_ical::names_time_zone(tzid);
                let _ = jmap_ical::defines_time_zone(&event, tzid);
            }

            if let Some(ref rule) = event.recurrence_rule {
                let _ = jmap_ical::unstateable_until(rule);
                let _ = jmap_ical::maps_recurrence_rule(rule);
            }

            if let Some(ref locations) = event.locations {
                let _ = jmap_ical::maps_locations(locations);
            }

            if let Some(ref vlocations) = event.virtual_locations {
                let _ = jmap_ical::maps_virtual_locations(vlocations);
            }

            if let Some(ref overrides) = event.recurrence_overrides {
                for (recurrence_id, patch) in overrides {
                    let _ = jmap_ical::maps_recurrence_override(&event, recurrence_id, patch);
                    let _ = jmap_ical::sends_recurrence_override(&event, recurrence_id, patch);
                }
            }

            let mut pruned = event.clone();
            jmap_ical::prune_time_zones(&mut pruned);
            let _ = event_to_ical(&pruned);
        }

        if let Ok(event_json) = serde_json::from_str::<jmap_proto::calendars::CalendarEvent>(text) {
            let ical1 = event_to_ical(&event_json);
            let _ = ical_to_event(&ical1);

            let _ = jmap_ical::scheduling_ical(&event_json, "REQUEST", None);
            let _ = jmap_ical::scheduling_ical(&event_json, "REPLY", None);
            let _ = jmap_ical::scheduling_ical(&event_json, "CANCEL", None);
            let _ = jmap_ical::scheduling_ical(&event_json, text, None);
            if let Some(ref overrides) = event_json.recurrence_overrides {
                for recurrence_id in overrides.keys() {
                    let _ = jmap_ical::scheduling_ical(&event_json, "REQUEST", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event_json, "REPLY", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event_json, "CANCEL", Some(recurrence_id));
                }
            }

            let _ = jmap_ical::maps_alerts(&event_json);
            let _ = jmap_ical::maps_time_zone(&event_json);

            if let Some(ref keywords) = event_json.keywords {
                for (key, val) in keywords {
                    let _ = jmap_ical::maps_keyword(key, val);
                }
            }

            if let Some(ref tzid) = event_json.time_zone {
                let _ = jmap_ical::unique_tzid_to_iana(tzid);
                let _ = jmap_ical::windows_time_zone_to_iana(tzid);
                let _ = jmap_ical::resolve_canonical_time_zone(tzid);
                let _ = jmap_ical::time_zone_definition(&event_json, tzid);
                let _ = jmap_ical::names_time_zone(tzid);
                let _ = jmap_ical::defines_time_zone(&event_json, tzid);
            }

            if let Some(ref rule) = event_json.recurrence_rule {
                let _ = jmap_ical::unstateable_until(rule);
                let _ = jmap_ical::maps_recurrence_rule(rule);
            }

            if let Some(ref locations) = event_json.locations {
                let _ = jmap_ical::maps_locations(locations);
            }

            if let Some(ref vlocations) = event_json.virtual_locations {
                let _ = jmap_ical::maps_virtual_locations(vlocations);
            }

            if let Some(ref overrides) = event_json.recurrence_overrides {
                for (recurrence_id, patch) in overrides {
                    let _ = jmap_ical::maps_recurrence_override(&event_json, recurrence_id, patch);
                    let _ = jmap_ical::sends_recurrence_override(&event_json, recurrence_id, patch);
                }
            }

            let mut pruned = event_json.clone();
            jmap_ical::prune_time_zones(&mut pruned);
            let _ = event_to_ical(&pruned);
        }
    }
}

#[test]
fn attendee_cn_tabs_reaches_fixed_point_stability() {
    let bytes: &[u8] = &[
        66, 69, 71, 73, 78, 58, 86, 67, 65, 76, 69, 78, 68, 65, 82, 10, 66, 69, 71, 73, 78, 58, 86,
        69, 86, 69, 78, 84, 10, 85, 73, 68, 58, 54, 49, 46, 101, 120, 97, 109, 112, 108, 101, 10,
        65, 84, 84, 69, 78, 68, 69, 69, 59, 67, 85, 84, 89, 80, 69, 61, 73, 69, 80, 84, 69, 68, 59,
        67, 78, 61, 34, 84, 114, 105, 108, 0, 0, 0, 10, 32, 65, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9,
        9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9,
        9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 115, 116, 114, 97, 34, 58, 109, 88,
        45, 77, 79, 90, 45, 71, 69, 78, 69, 82, 65, 84, 73, 79, 78, 58, 53, 10, 69, 78, 68, 58, 86,
        69, 86, 69, 78, 84, 10, 69, 78, 68, 58, 86, 67, 65, 76, 69, 78, 68, 65, 82, 10,
    ];
    let text = std::str::from_utf8(bytes).unwrap();
    let event1 = jmap_ical::ical_to_event(text).unwrap();
    let ical2 = jmap_ical::event_to_ical(&event1);
    let event2 = jmap_ical::ical_to_event(&ical2).unwrap();
    let ical3 = jmap_ical::event_to_ical(&event2);
    let event3 = jmap_ical::ical_to_event(&ical3).unwrap();
    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn roundtrip_ten_or_more_participants_reaches_fixed_point_stability() {
    let ical = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//evolution-jmap//Test Fixture//EN\r\n\
BEGIN:VEVENT\r\n\
UID:ten-participants-2026\r\n\
DTSTART:20261118T100000Z\r\n\
ORGANIZER;CN=\"Alice\":mailto:alice@example.com\r\n\
ATTENDEE;CN=\"Bob\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:bob@example.com\r\n\
ATTENDEE;CN=\"Carol\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:carol@example.com\r\n\
ATTENDEE;CN=\"Dave\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:dave@example.com\r\n\
ATTENDEE;CN=\"Eve\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:eve@example.com\r\n\
ATTENDEE;CN=\"Frank\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:frank@example.com\r\n\
ATTENDEE;CN=\"Grace\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:grace@example.com\r\n\
ATTENDEE;CN=\"Heidi\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:heidi@example.com\r\n\
ATTENDEE;CN=\"Ivan\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:ivan@example.com\r\n\
ATTENDEE;CN=\"Judy\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:judy@example.com\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn exists_rejects_arbitrary_short_or_non_ascii_strings_without_panic() {
    assert!(!jmap_ical::event::exists("", ""));
    assert!(!jmap_ical::event::exists("2026", "12"));
    assert!(!jmap_ical::event::exists("20261121", ""));
    assert!(!jmap_ical::event::exists("20261121", "1200"));
    assert!(!jmap_ical::event::exists("🦀🦀🦀🦀", "120000"));
    assert!(jmap_ical::event::exists("20261121", "120000"));
}

#[test]
fn duration_overflowing_u32_with_custom_value_param_reaches_fixed_point_stability() {
    let ical = "BEGIN:VCALENDAR\n\
PRODIDMyN\n\
BEGIN:VEVENT\n\
USCTIg\n\
BEGIN:VALARM\n\
ACTION:DISPLAY\n\
TRIGGER;VALUE=vDURATION:-P99999999991D\n\
DESCRIOTION:RETFhon starts tomow\n\
END:VALARM\n\
X-CALDA2\n\
X-FTMAIL-1\n\
END:VEVENT\n\
END:VCALENDAR\n";
    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
    assert!(
        event1.alerts.is_none(),
        "Trigger duration above u32::MAX must be dropped rather than truncated on re-import"
    );
}

#[test]
fn duration_with_zero_components_alongside_nonzero_reaches_fixed_point_stability() {
    let ical = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:test-mixed-zero-dur\r\n\
DTSTART:20261012T093000Z\r\n\
DURATION;VALUE=X-CUSTOM:P0W1DT0H5M0S\r\n\
BEGIN:VALARM\r\n\
ACTION:DISPLAY\r\n\
TRIGGER;VALUE=X-CUSTOM:-P0DT1H\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
    assert_eq!(event1.duration.as_deref(), Some("P1DT5M"));
}

#[test]
fn stated_duration_enforces_u32_bounds_and_omits_zero_components() {
    assert_eq!(
        jmap_ical::event::stated_duration("P4294967295D"),
        Some("P4294967295D".to_owned())
    );
    assert_eq!(jmap_ical::event::stated_duration("P4294967296D"), None);
    assert_eq!(jmap_ical::event::stated_duration("P99999999991D"), None);
    assert_eq!(
        jmap_ical::event::stated_duration("P00000000000000000001D"),
        Some("P1D".to_owned())
    );
    assert_eq!(
        jmap_ical::event::stated_duration("P00000000000000000000D"),
        Some("PT0S".to_owned())
    );
    assert_eq!(
        jmap_ical::event::stated_duration("P0DT1H"),
        Some("PT1H".to_owned())
    );
    assert_eq!(
        jmap_ical::event::stated_duration("P1DT0H"),
        Some("P1D".to_owned())
    );
    assert_eq!(
        jmap_ical::event::stated_duration("P0W1DT0H5M0S"),
        Some("P1DT5M".to_owned())
    );

    let double_sign = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:double-sign\r\n\
        DTSTART:20261012T093000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n\
        TRIGGER;VALUE=X-CUSTOM:-+PT1H\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let ev = ical_to_event(double_sign).expect("parse succeeds");
    assert!(ev.alerts.is_none(), "double-signed offset must be rejected");
}

#[test]
fn tzid_with_control_chars_between_spaces_reaches_fixed_point_stability() {
    // Minimized from fuzz_ical_roundtrip: backslash-escaped forbidden RFC 5545
    // parameter control characters (such as `\\\x00`) pass through calcard's
    // tokenizer and separate two spaces on pass 1, then calcard's parameter
    // writer drops the controls and exposes the double space to
    // normalize_keyword on pass 2.
    let ical = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:tzid-ctrl-spaces\r\n",
        "DTSTART;TZID=Europe/London\\A\x0b\\A\x0b\x01\x00\x00LENDAR\n",
        "  \\\x00   0\x01\x00\x00LENDAR:20261012T093000\r\n",
        "DURATION:PT1H\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
    assert_eq!(
        event1.time_zone.as_deref(),
        Some("Europe/LondonAALENDAR 0LENDAR")
    );
}

#[test]
fn param_values_with_ascii_controls_reach_fixed_point_stability() {
    // Backslash-escaped control bytes forbidden in RFC 5545 parameter values
    // (0x00-0x08, 0x0B-0x0C, 0x0E-0x1F, 0x7F) must not break fixed-point
    // roundtrip when they separate spaces, pad a value, or make up the whole
    // value.
    let cases = [
        concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:p1\r\n",
            "DTSTART;TZID=\"Europe/London \\\x00 foo\":20261012T093000\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        ),
        concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:p2\r\n",
            "DTSTART;TZID=\"\\\x00\\\x07\\\x7f\":20261012T093000\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        ),
        concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:p3\r\n",
            "DTSTART:20261012T093000Z\r\n",
            "ATTENDEE;CN=\"Alice \\\x01 Smith\":mailto:alice@example.com\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        ),
        concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:p4\r\n",
            "DTSTART:20261012T093000Z\r\n",
            "CONFERENCE;VALUE=URI;LABEL=\" \\\x0b \":https://meet.example.com/room\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        ),
    ];
    for ical in cases {
        let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
        let ical2 = event_to_ical(&event1);
        let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
        let ical3 = event_to_ical(&event2);
        let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

        assert_eq!(
            ical2, ical3,
            "Export_2 and Export_3 must be byte-identical fixed point for {ical:?}"
        );
        assert_eq!(
            event2, event3,
            "Event_2 and Event_3 must be identical fixed point for {ical:?}"
        );
    }
}

#[test]
fn vtimezone_malformed_rrule_parts_reach_fixed_point_stability() {
    // Minimized from fuzz_ical_roundtrip: a custom VTIMEZONE observance with a
    // malformed, unknown, duplicate, or unemittable RRULE part (such as
    // `BYMONTH03` missing `=`) caused zone::offset_at to refuse the zone on
    // pass 1 (keeping UNTIL with trailing `Z`), while read_observance dropped
    // the bad part and emitted a clean VTIMEZONE that zone::offset_at accepted
    // on pass 2 (converting UNTIL to local time without `Z`).
    let bad_daylight_rules = [
        "FREQ=YEARLY;BYMONTH03;BYDAY=2SU",
        "FREQ=YEARLY;BYMONTH=3;BYDAY=2SU;X-FOO=1",
        "FREQ=YEARLY;BYMONTH=bad;BYMONTH=3;BYDAY=2SU",
        "FREQ=YEARLY;RSCALE=GREGORIAN;BYMONTH=3;BYDAY=2SU",
        "FREQ=YEARLY;SKIP=OMIT;BYMONTH=3;BYDAY=2SU",
    ];
    for bad_rule in bad_daylight_rules {
        let ical = format!(
            "BEGIN:VCALENDAR\r\n\
             VERSION:2.0\r\n\
             PRODID:-//Test//EN\r\n\
             BEGIN:VTIMEZONE\r\n\
             TZID:/example.org/Custom_Eastern\r\n\
             BEGIN:STANDARD\r\n\
             DTSTART:19701101T020000\r\n\
             RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\n\
             TZOFFSETFROM:-0400\r\n\
             TZOFFSETTO:-0500\r\n\
             TZNAME:EST\r\n\
             END:STANDARD\r\n\
             BEGIN:DAYLIGHT\r\n\
             DTSTART:19700308T020000\r\n\
             RRULE:{bad_rule}\r\n\
             TZOFFSETFROM:-0500\r\n\
             TZOFFSETTO:-0400\r\n\
             TZNAME:EDT\r\n\
             END:DAYLIGHT\r\n\
             END:VTIMEZONE\r\n\
             BEGIN:VEVENT\r\n\
             UID:custom-tz-malformed-rrule\r\n\
             DTSTART;TZID=/example.org/Custom_Eastern:20261015T140000\r\n\
             RRULE:FREQ=WEEKLY;BYDAY=MO;UNTIL=20261221T093000Z\r\n\
             END:VEVENT\r\n\
             END:VCALENDAR\r\n"
        );
        let event1 = ical_to_event(&ical).expect("Pass 1 import succeeds");
        assert_eq!(
            event1.time_zones, None,
            "malformed observance RRULE {bad_rule} must drop the VTIMEZONE definition"
        );
        let ical2 = event_to_ical(&event1);
        let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
        let ical3 = event_to_ical(&event2);
        let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

        assert_eq!(
            ical2, ical3,
            "Export_2 and Export_3 must be byte-identical fixed point for {bad_rule}"
        );
        assert_eq!(
            event2, event3,
            "Event_2 and Event_3 must be identical fixed point for {bad_rule}"
        );
    }
}

#[test]
fn duplicate_vtimezone_with_same_tzid_reaches_fixed_point_stability() {
    // First VTIMEZONE is valid, second has an unparseable observance rule.
    // stated_zones and read_time_zones must pick the same VTIMEZONE component.
    let ical = "BEGIN:VCALENDAR\r\n\
        VERSION:2.0\r\n\
        PRODID:-//Test//EN\r\n\
        BEGIN:VTIMEZONE\r\n\
        TZID:/example.org/Dup_Zone\r\n\
        BEGIN:STANDARD\r\n\
        DTSTART:19701101T020000\r\n\
        RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\n\
        TZOFFSETFROM:-0400\r\n\
        TZOFFSETTO:-0500\r\n\
        END:STANDARD\r\n\
        END:VTIMEZONE\r\n\
        BEGIN:VTIMEZONE\r\n\
        TZID:/example.org/Dup_Zone\r\n\
        BEGIN:STANDARD\r\n\
        DTSTART:19701101T020000\r\n\
        RRULE:FREQ=MONTHLY;BYDAY=1SU\r\n\
        TZOFFSETFROM:-0400\r\n\
        TZOFFSETTO:-0500\r\n\
        END:STANDARD\r\n\
        END:VTIMEZONE\r\n\
        BEGIN:VEVENT\r\n\
        UID:dup-vtimezone\r\n\
        DTSTART;TZID=/example.org/Dup_Zone:20261015T140000\r\n\
        RRULE:FREQ=WEEKLY;UNTIL=20261221T093000Z\r\n\
        END:VEVENT\r\n\
        END:VCALENDAR\r\n";

    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 re-import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 re-import succeeds");

    assert_eq!(
        ical2, ical3,
        "Export_2 and Export_3 must be byte-identical fixed point"
    );
    assert_eq!(
        event2, event3,
        "Event_2 and Event_3 must be identical fixed point"
    );
}

#[test]
fn vtimezone_observance_local_until_across_year_boundary_matches_utc_until() {
    // An observance with positive TZOFFSETFROM (+0500) and a local UNTIL on
    // Jan 1 (2025-01-01T02:00:00) converts on export to UTC Dec 31 of the
    // previous year (2024-12-31T21:00:00Z). Re-importing the UTC UNTIL must
    // still include the 2025-01-01T01:00:00 local transition.
    let ical = "BEGIN:VCALENDAR\r\n\
        VERSION:2.0\r\n\
        PRODID:-//Test//EN\r\n\
        BEGIN:VTIMEZONE\r\n\
        TZID:/example.org/Year_Boundary\r\n\
        BEGIN:STANDARD\r\n\
        DTSTART:19700601T000000\r\n\
        RRULE:FREQ=YEARLY;BYMONTH=6;BYMONTHDAY=1\r\n\
        TZOFFSETFROM:+0600\r\n\
        TZOFFSETTO:+0500\r\n\
        END:STANDARD\r\n\
        BEGIN:DAYLIGHT\r\n\
        DTSTART:19700101T010000\r\n\
        RRULE:FREQ=YEARLY;UNTIL=20250101T020000\r\n\
        TZOFFSETFROM:+0500\r\n\
        TZOFFSETTO:+0600\r\n\
        END:DAYLIGHT\r\n\
        END:VTIMEZONE\r\n\
        BEGIN:VEVENT\r\n\
        UID:year-boundary-until\r\n\
        DTSTART;TZID=/example.org/Year_Boundary:20250301T120000\r\n\
        RRULE:FREQ=DAILY;UNTIL=20250310T120000Z\r\n\
        END:VEVENT\r\n\
        END:VCALENDAR\r\n";

    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    assert_eq!(
        event1
            .recurrence_rule
            .as_ref()
            .and_then(|r| r.until.as_deref()),
        Some("2025-03-10T18:00:00"),
        "Pass 1 must apply DAYLIGHT (+0600) from the 2025-01-01 transition"
    );
    let ical2 = event_to_ical(&event1);
    assert!(
        ical2.contains("UNTIL=20241231T210000Z"),
        "Pass 2 exports observance UNTIL in UTC: {ical2}"
    );
    let parsed2 = jmap_ical::event::parse_ical(&ical2).expect("parse pass 2");
    let observances2: Vec<_> = parsed2
        .components
        .iter()
        .filter(|c| matches!(c.component_type.as_str(), "STANDARD" | "DAYLIGHT"))
        .collect();
    assert_eq!(
        jmap_ical::event::zone_offset_at(&observances2, "2025-03-10T12:00:00"),
        Some(6 * 3600),
        "Pass 2 UTC UNTIL on 2024-12-31Z must still include the 2025-01-01 local transition"
    );
}

#[test]
fn override_without_organizer_and_mixed_case_attendee_reaches_fixed_point() {
    // Minimized fuzz_ical_roundtrip crash: series ORGANIZER has mixed case
    // (`exampLe.com`), override omits ORGANIZER and lists the same address in
    // lowercase (`example.com`). Inheriting `organizerCalendarAddress` must
    // align the synthesized ORGANIZER and matching ATTENDEE on the first export.
    let ical = "BEGIN:VCALENDAR\r\n\
        VERSION:2.0\r\n\
        BEGIN:VEVENT\r\n\
        UID:mixed-case-override-org\r\n\
        DTSTART:20260915T100000\r\n\
        ORGANIZER;CN=Jane Doe:mailto:jane.doe@exampLe.com\r\n\
        END:VEVENT\r\n\
        BEGIN:VEVENT\r\n\
        UID:mixed-case-override-org\r\n\
        RECURRENCE-ID:20261020T100000\r\n\
        DTSTART:20261020T103000\r\n\
        ATTENDEE;CN=Jane Doe:mailto:jane.doe@example.com\r\n\
        END:VEVENT\r\n\
        END:VCALENDAR\r\n";

    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 import succeeds");

    assert_eq!(ical2, ical3, "Export_2 and Export_3 must match");
    assert_eq!(event2, event3, "Event_2 and Event_3 must match");
}

#[test]
fn override_without_organizer_reorders_matching_attendee_to_fixed_point() {
    // Override omits ORGANIZER and lists another attendee before the series
    // organizer. Synthesizing ORGANIZER from inherited organizerCalendarAddress
    // must place the matching attendee first so export_2 matches export_3.
    let ical = "BEGIN:VCALENDAR\r\n\
        VERSION:2.0\r\n\
        BEGIN:VEVENT\r\n\
        UID:reordered-override-org\r\n\
        DTSTART:20260915T100000\r\n\
        ORGANIZER;CN=Jane Doe:mailto:jane@example.com\r\n\
        ATTENDEE;CN=Jane Doe:mailto:jane@example.com\r\n\
        ATTENDEE;CN=Bob Smith:mailto:bob@example.com\r\n\
        END:VEVENT\r\n\
        BEGIN:VEVENT\r\n\
        UID:reordered-override-org\r\n\
        RECURRENCE-ID:20261020T100000\r\n\
        DTSTART:20261020T103000\r\n\
        ATTENDEE;CN=Bob Smith:mailto:bob@example.com\r\n\
        ATTENDEE;CN=Jane Doe:mailto:jane@example.com\r\n\
        END:VEVENT\r\n\
        END:VCALENDAR\r\n";

    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 import succeeds");

    assert_eq!(ical2, ical3, "Export_2 and Export_3 must match");
    assert_eq!(event2, event3, "Event_2 and Event_3 must match");
}

#[test]
fn override_without_organizer_copies_sent_by_onto_synthesized_organizer() {
    // Override omits ORGANIZER, and the ATTENDEE matching the inherited
    // organizerCalendarAddress carries SENT-BY. Both ORGANIZER and ATTENDEE
    // must carry SENT-BY on export_2 so export_2 matches export_3.
    let ical = "BEGIN:VCALENDAR\r\n\
        VERSION:2.0\r\n\
        BEGIN:VEVENT\r\n\
        UID:sent-by-override-org\r\n\
        DTSTART:20260915T100000\r\n\
        ORGANIZER:mailto:jane@example.com\r\n\
        ATTENDEE:mailto:bob@example.com\r\n\
        END:VEVENT\r\n\
        BEGIN:VEVENT\r\n\
        UID:sent-by-override-org\r\n\
        RECURRENCE-ID:20261020T100000\r\n\
        DTSTART:20261020T103000\r\n\
        ATTENDEE;SENT-BY=\"mailto:sec@example.com\":mailto:jane@example.com\r\n\
        END:VEVENT\r\n\
        END:VCALENDAR\r\n";

    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 import succeeds");

    assert_eq!(ical2, ical3, "Export_2 and Export_3 must match");
    assert_eq!(event2, event3, "Event_2 and Event_3 must match");
}

#[test]
fn override_omitting_only_organizer_reaches_fixed_point() {
    // Override has no other changes besides omitting ORGANIZER. Once the
    // inherited organizerCalendarAddress restores the identical guest lines,
    // modified_instance must not emit a detached VEVENT that disappears on
    // the next round trip.
    let ical = "BEGIN:VCALENDAR\r\n\
        VERSION:2.0\r\n\
        BEGIN:VEVENT\r\n\
        UID:only-missing-org-override\r\n\
        DTSTART:20260915T100000\r\n\
        ORGANIZER;CN=Jane Doe:mailto:jane@example.com\r\n\
        ATTENDEE;CN=Jane Doe:mailto:jane@example.com\r\n\
        END:VEVENT\r\n\
        BEGIN:VEVENT\r\n\
        UID:only-missing-org-override\r\n\
        RECURRENCE-ID:20261020T100000\r\n\
        DTSTART:20261020T100000\r\n\
        ATTENDEE;CN=Jane Doe:mailto:jane@example.com\r\n\
        END:VEVENT\r\n\
        END:VCALENDAR\r\n";

    let event1 = ical_to_event(ical).expect("Pass 1 import succeeds");
    let ical2 = event_to_ical(&event1);
    let event2 = ical_to_event(&ical2).expect("Pass 2 import succeeds");
    let ical3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ical3).expect("Pass 3 import succeeds");

    assert_eq!(ical2, ical3, "Export_2 and Export_3 must match");
    assert_eq!(event2, event3, "Event_2 and Event_3 must match");
}

#[test]
fn organizer_calendar_address_aligns_matching_non_owner_attendee() {
    // A JSCalendar event with organizerCalendarAddress and a matching non-owner
    // participant listed after another guest must emit ORGANIZER and the
    // matching ATTENDEE first with the organizer address casing, CN, and SENT-BY.
    let event: jmap_proto::calendars::CalendarEvent = serde_json::from_value(serde_json::json!({
        "@type": "Event",
        "uid": "fallback-org-align",
        "start": "2026-09-15T10:00:00",
        "organizerCalendarAddress": "mailto:olga@example.com",
        "participants": {
            "a": {
                "@type": "Participant",
                "name": "Bob",
                "calendarAddress": "mailto:bob@example.com",
                "roles": {"attendee": true}
            },
            "o": {
                "@type": "Participant",
                "name": "Olga",
                "calendarAddress": "MAILTO:Olga@example.com",
                "sentBy": "sec@example.com",
                "roles": {"attendee": true}
            }
        }
    }))
    .expect("valid event JSON");

    let ical1 = event_to_ical(&event);
    let event2 = ical_to_event(&ical1).expect("re-import succeeds");
    let ical2 = event_to_ical(&event2);

    let unfolded = ical1.replace("\r\n ", "");
    assert_eq!(ical1, ical2, "First export must already be a fixed point");
    assert!(
        unfolded.contains(
            "ORGANIZER;CN=Olga;SENT-BY=\"mailto:sec@example.com\":mailto:olga@example.com"
        ),
        "ORGANIZER carries CN, SENT-BY, and organizerCalendarAddress casing:\n{ical1}"
    );
    assert!(
        unfolded.contains(
            "ATTENDEE;CN=Olga;ROLE=REQ-PARTICIPANT;SENT-BY=\"mailto:sec@example.com\":mailto:olga@example.com"
        ),
        "ATTENDEE matches organizerCalendarAddress casing:\n{ical1}"
    );
}
