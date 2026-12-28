// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Time zone identifiers containing control characters must be cleaned
//! identically in `TZID` parameters (`DTSTART`, `EXDATE`, `RDATE`,
//! `RECURRENCE-ID`) and in `VTIMEZONE` `TZID` properties so the two always
//! match and round trips reach a fixed point.

use jmap_ical::event::vtimezone_of;
use jmap_ical::{defines_time_zone, event_to_ical, ical_to_event, maps_time_zone, scheduling_ical};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn unfold(ics: &str) -> String {
    ics.replace("\r\n ", "").replace("\r\n\t", "")
}

fn custom_tz_definition(tzid: &str) -> Value {
    json!({
        "@type": "TimeZone",
        "tzId": tzid,
        "standard": [{
            "@type": "TimeZoneRule",
            "start": "1970-01-01T00:00:00",
            "offsetFrom": "+05:00",
            "offsetTo": "+05:00",
            "names": { "CUST": true }
        }]
    })
}

fn custom_event(tzid: &str) -> CalendarEvent {
    serde_json::from_value(json!({
        "@type": "Event",
        "id": "tz-ctrl-1",
        "title": "Standup",
        "start": "2026-01-15T13:00:00",
        "duration": "PT1H",
        "timeZone": tzid,
        "timeZones": {
            tzid: custom_tz_definition(tzid)
        }
    }))
    .unwrap()
}

fn custom_recurring_event(tzid: &str) -> CalendarEvent {
    serde_json::from_value(json!({
        "@type": "Event",
        "id": "tz-ctrl-recur-1",
        "title": "Weekly Standup",
        "start": "2026-01-15T13:00:00",
        "duration": "PT1H",
        "timeZone": tzid,
        "recurrenceRule": {
            "@type": "RecurrenceRule",
            "frequency": "weekly",
            "count": 4
        },
        "recurrenceOverrides": {
            "2026-01-22T13:00:00": { "excluded": true },
            "2026-01-29T13:00:00": { "title": "Renamed Occurrence" }
        },
        "timeZones": {
            tzid: custom_tz_definition(tzid)
        }
    }))
    .unwrap()
}

#[test]
fn custom_zone_with_inner_c0_control_matches_vtimezone_and_round_trips() {
    let raw_tz = "/exa\u{0001}mple/Zone";
    let event = custom_event(raw_tz);

    assert!(!defines_time_zone(&event, raw_tz));
    assert!(!maps_time_zone(&event));

    for ics in [
        event_to_ical(&event),
        scheduling_ical(&event, "REQUEST", None),
        scheduling_ical(&event, "REQUEST", Some("2026-01-15T13:00:00")),
    ] {
        let unfolded = unfold(&ics);
        assert!(
            !unfolded.contains('\u{0001}'),
            "control character leaked into iCalendar:\n{unfolded}"
        );
        assert!(
            unfolded.contains("TZID:/example/Zone\r\n"),
            "VTIMEZONE TZID must match cleaned name:\n{unfolded}"
        );
        assert!(
            unfolded.contains("DTSTART;TZID=/example/Zone:20260115T130000\r\n"),
            "DTSTART TZID must match cleaned name:\n{unfolded}"
        );
    }

    let ics1 = event_to_ical(&event);
    let parsed1 = ical_to_event(&ics1).expect("first parse succeeds");
    assert_eq!(parsed1.time_zone.as_deref(), Some("/example/Zone"));
    assert!(
        parsed1
            .time_zones
            .as_ref()
            .is_some_and(|zones| zones.contains_key("/example/Zone")),
        "VTIMEZONE definition must survive round trip: {:?}",
        parsed1.time_zones
    );
    assert!(defines_time_zone(&parsed1, "/example/Zone"));
    assert!(maps_time_zone(&parsed1));

    let ics2 = event_to_ical(&parsed1);
    let parsed2 = ical_to_event(&ics2).expect("second parse succeeds");
    assert_eq!(ics1, ics2, "export must reach fixed point in one pass");
    assert_eq!(parsed1, parsed2, "parsed event must reach fixed point");
}

#[test]
fn custom_zone_with_various_control_characters_matches_vtimezone() {
    let cases = [
        "/exa\u{0000}mple/Zone",
        "/exa\u{0007}mple/Zone",
        "/exa\tmple/Zone",
        "/exa\nmple/Zone",
        "/exa\rmple/Zone",
        "/exa\r\nmple/Zone",
        "/exa\u{007f}mple/Zone",
        "/exa\u{0085}mple/Zone",
        "\u{0001}/example/Zone",
        "/example/Zone\u{0007}",
        "/example/Zone\u{0001}\\",
        " /exa\u{0001}mple/Zone\n ",
    ];

    for raw_tz in cases {
        let event = custom_recurring_event(raw_tz);
        assert!(
            !defines_time_zone(&event, raw_tz),
            "dirty zone must not pass defines_time_zone for {raw_tz:?}"
        );

        let ics1 = event_to_ical(&event);
        let unfolded = unfold(&ics1);
        assert!(
            unfolded.contains("TZID:/example/Zone\r\n"),
            "missing cleaned VTIMEZONE TZID for {raw_tz:?}:\n{unfolded}"
        );
        assert!(
            unfolded.contains("DTSTART;TZID=/example/Zone:20260115T130000\r\n"),
            "missing cleaned DTSTART TZID for {raw_tz:?}:\n{unfolded}"
        );
        assert!(
            unfolded.contains("EXDATE;TZID=/example/Zone:20260122T130000\r\n"),
            "missing cleaned EXDATE TZID for {raw_tz:?}:\n{unfolded}"
        );
        assert!(
            unfolded.contains("RECURRENCE-ID;TZID=/example/Zone:20260129T130000\r\n"),
            "missing cleaned RECURRENCE-ID TZID for {raw_tz:?}:\n{unfolded}"
        );

        let parsed1 = ical_to_event(&ics1).expect("first parse succeeds");
        assert_eq!(
            parsed1.time_zone.as_deref(),
            Some("/example/Zone"),
            "parsed timeZone mismatch for {raw_tz:?}"
        );
        assert!(
            parsed1
                .time_zones
                .as_ref()
                .is_some_and(|zones| zones.contains_key("/example/Zone")),
            "parsed timeZones missing cleaned entry for {raw_tz:?}: {:?}",
            parsed1.time_zones
        );

        let ics2 = event_to_ical(&parsed1);
        let parsed2 = ical_to_event(&ics2).expect("second parse succeeds");
        assert_eq!(ics1, ics2, "ics oscillated for {raw_tz:?}");
        assert_eq!(parsed1, parsed2, "parsed event oscillated for {raw_tz:?}");
    }
}

#[test]
fn control_only_zone_becomes_floating_without_vtimezone() {
    for raw_tz in ["\u{0001}\u{0007}", " \r\n\t ", "\u{0000}\\"] {
        assert!(
            vtimezone_of(raw_tz, &custom_tz_definition(raw_tz)).is_none(),
            "vtimezone_of must reject control-only name {raw_tz:?}"
        );

        let event = custom_event(raw_tz);
        let ics1 = event_to_ical(&event);
        let unfolded = unfold(&ics1);
        assert!(
            !unfolded.contains("BEGIN:VTIMEZONE"),
            "control-only zone must not emit VTIMEZONE for {raw_tz:?}:\n{unfolded}"
        );
        assert!(
            unfolded.contains("DTSTART:20260115T130000\r\n"),
            "control-only zone must emit floating DTSTART for {raw_tz:?}:\n{unfolded}"
        );

        let parsed1 = ical_to_event(&ics1).expect("parse succeeds");
        assert_eq!(parsed1.time_zone, None);
        assert_eq!(parsed1.time_zones, None);
        assert_eq!(ics1, event_to_ical(&parsed1));
    }
}

#[test]
fn zone_cleaning_to_iana_or_utc_emits_no_redundant_vtimezone() {
    let utc_event = custom_event("Etc/\u{0001}UTC");
    let utc_ics = unfold(&event_to_ical(&utc_event));
    assert!(
        !utc_ics.contains("BEGIN:VTIMEZONE"),
        "UTC-cleaned zone must not emit VTIMEZONE:\n{utc_ics}"
    );
    assert!(
        utc_ics.contains("DTSTART:20260115T130000Z\r\n"),
        "UTC-cleaned zone must emit UTC Z DTSTART:\n{utc_ics}"
    );

    let iana_event = custom_event("Europe/\u{0001}Berlin");
    let iana_ics = unfold(&event_to_ical(&iana_event));
    assert!(
        !iana_ics.contains("BEGIN:VTIMEZONE"),
        "IANA-cleaned zone must not emit VTIMEZONE:\n{iana_ics}"
    );
    assert!(
        iana_ics.contains("DTSTART;TZID=Europe/Berlin:20260115T130000\r\n"),
        "IANA-cleaned zone must emit cleaned IANA TZID:\n{iana_ics}"
    );
}

#[test]
fn import_with_control_character_in_both_vtimezone_and_dtstart_matches() {
    let ics = "BEGIN:VCALENDAR\r\n\
               VERSION:2.0\r\n\
               PRODID:-//Test//Test//EN\r\n\
               BEGIN:VTIMEZONE\r\n\
               TZID:/exa\u{0001}mple/Zone\r\n\
               BEGIN:STANDARD\r\n\
               DTSTART:19700101T000000\r\n\
               TZOFFSETFROM:+0500\r\n\
               TZOFFSETTO:+0500\r\n\
               END:STANDARD\r\n\
               END:VTIMEZONE\r\n\
               BEGIN:VEVENT\r\n\
               UID:tz-import-1\r\n\
               DTSTART;TZID=/exa\u{0001}mple/Zone:20260115T130000\r\n\
               DURATION:PT1H\r\n\
               SUMMARY:Standup\r\n\
               END:VEVENT\r\n\
               END:VCALENDAR\r\n";

    let event = ical_to_event(ics).expect("import succeeds");
    assert_eq!(event.time_zone.as_deref(), Some("/example/Zone"));
    assert!(
        event
            .time_zones
            .as_ref()
            .is_some_and(|zones| zones.contains_key("/example/Zone")),
        "VTIMEZONE with control char must match cleaned DTSTART TZID: {:?}",
        event.time_zones
    );

    let ics2 = event_to_ical(&event);
    let event2 = ical_to_event(&ics2).expect("second import succeeds");
    assert_eq!(event, event2);
    assert_eq!(ics2, event_to_ical(&event2));
}

#[test]
fn zones_cleaning_to_same_name_deduplicate_and_keep_valid_definition() {
    // Both series and occurrence clean to `/example/Zone` and both have definitions:
    // emit only one VTIMEZONE.
    let both_defined: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "id": "tz-dedup-1",
        "title": "Series",
        "start": "2026-01-15T13:00:00",
        "duration": "PT1H",
        "timeZone": "/exa\u{0001}mple/Zone",
        "recurrenceRule": { "@type": "RecurrenceRule", "frequency": "weekly", "count": 2 },
        "recurrenceOverrides": {
            "2026-01-22T13:00:00": { "timeZone": "/example/Zone" }
        },
        "timeZones": {
            "/exa\u{0001}mple/Zone": custom_tz_definition("/exa\u{0001}mple/Zone"),
            "/example/Zone": custom_tz_definition("/example/Zone")
        }
    }))
    .unwrap();
    let ics_both = unfold(&event_to_ical(&both_defined));
    assert_eq!(
        ics_both.matches("BEGIN:VTIMEZONE").count(),
        1,
        "must emit only one VTIMEZONE for cleaned name:\n{ics_both}"
    );
    assert!(ics_both.contains("TZID:/example/Zone\r\n"));

    // Series zone has no definition, occurrence zone cleans to the same name and does:
    // the occurrence's definition must still be emitted.
    let occ_defined: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "id": "tz-dedup-2",
        "title": "Series",
        "start": "2026-01-15T13:00:00",
        "duration": "PT1H",
        "timeZone": "/exa\u{0001}mple/Zone",
        "recurrenceRule": { "@type": "RecurrenceRule", "frequency": "weekly", "count": 2 },
        "recurrenceOverrides": {
            "2026-01-22T13:00:00": { "timeZone": "/example/Zone" }
        },
        "timeZones": {
            "/example/Zone": custom_tz_definition("/example/Zone")
        }
    }))
    .unwrap();
    let ics_occ = unfold(&event_to_ical(&occ_defined));
    assert_eq!(
        ics_occ.matches("BEGIN:VTIMEZONE").count(),
        1,
        "missing definition on first zone must not shadow defined occurrence zone:\n{ics_occ}"
    );
    assert!(ics_occ.contains("TZID:/example/Zone\r\n"));
}
