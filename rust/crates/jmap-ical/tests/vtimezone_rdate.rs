// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Custom `VTIMEZONE` observance `RDATE` transitions mapped to and from
//! RFC 8984 Section 4.7.2 `TimeZoneRule.recurrenceOverrides`.

use jmap_ical::event::{maps_time_zone, observance, parse_ical, vtimezone_of, zone_offset_at};
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

const CUSTOM_TZID: &str = "/example.com/Historic-DST";

fn unfolded(ics: &str) -> String {
    ics.replace("\r\n ", "")
}

fn lines_matching(ics: &str, prefix: &str) -> Vec<String> {
    unfolded(ics)
        .lines()
        .filter(|line| line.starts_with(prefix))
        .map(str::to_owned)
        .collect()
}

fn wrap_event(vtimezone: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         {vtimezone}\
         BEGIN:VEVENT\r\n\
         UID:tz-rdate-1\r\n\
         SUMMARY:Historic Zone Event\r\n\
         DTSTART;TZID={CUSTOM_TZID}:20260615T100000\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

fn event_with_zone(definition: Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.id = Some("tz-rdate-1".into());
    event.title = Some("Historic Zone Event".to_owned());
    event.start = Some("2026-06-15T10:00:00".to_owned());
    event.time_zone = Some(CUSTOM_TZID.to_owned());
    event.duration = Some("PT1H".to_owned());
    event.time_zones =
        serde_json::from_value(json!({CUSTOM_TZID: definition})).expect("timeZones map");
    event
}

fn rdate_only_vtimezone() -> String {
    format!(
        "BEGIN:VTIMEZONE\r\n\
         TZID:{CUSTOM_TZID}\r\n\
         BEGIN:STANDARD\r\n\
         DTSTART:20241027T030000\r\n\
         TZOFFSETFROM:+0200\r\n\
         TZOFFSETTO:+0100\r\n\
         RDATE:20251026T030000\r\n\
         RDATE:20261025T030000\r\n\
         TZNAME:HST\r\n\
         END:STANDARD\r\n\
         BEGIN:DAYLIGHT\r\n\
         DTSTART:20250330T020000\r\n\
         TZOFFSETFROM:+0100\r\n\
         TZOFFSETTO:+0200\r\n\
         RDATE:20260329T020000,20270328T020000\r\n\
         TZNAME:HDT\r\n\
         END:DAYLIGHT\r\n\
         END:VTIMEZONE\r\n"
    )
}

#[test]
fn vtimezone_observance_rdates_roundtrip_as_recurrence_overrides() {
    let ics = wrap_event(&rdate_only_vtimezone());
    let event = ical_to_event(&ics).expect("parse custom vtimezone with RDATE");

    assert_eq!(event.time_zone.as_deref(), Some(CUSTOM_TZID));
    assert!(maps_time_zone(&event));

    let expected = json!({
        CUSTOM_TZID: {
            "@type": "TimeZone",
            "tzId": CUSTOM_TZID,
            "standard": [{
                "@type": "TimeZoneRule",
                "start": "2024-10-27T03:00:00",
                "offsetFrom": "+0200",
                "offsetTo": "+0100",
                "recurrenceOverrides": {
                    "2025-10-26T03:00:00": {},
                    "2026-10-25T03:00:00": {},
                },
                "names": {"HST": true},
            }],
            "daylight": [{
                "@type": "TimeZoneRule",
                "start": "2025-03-30T02:00:00",
                "offsetFrom": "+0100",
                "offsetTo": "+0200",
                "recurrenceOverrides": {
                    "2026-03-29T02:00:00": {},
                    "2027-03-28T02:00:00": {},
                },
                "names": {"HDT": true},
            }],
        }
    });
    assert_eq!(
        serde_json::to_value(&event.time_zones).expect("timeZones json"),
        expected
    );

    let drawn = event_to_ical(&event);
    assert_eq!(
        lines_matching(&drawn, "RDATE:"),
        vec![
            "RDATE:20251026T030000",
            "RDATE:20261025T030000",
            "RDATE:20260329T020000",
            "RDATE:20270328T020000",
        ],
        "emitted VTIMEZONE must carry all RDATE transitions in deterministic order: {drawn}"
    );

    // Fixed-point stability across a second round-trip.
    let reparsed = ical_to_event(&drawn).expect("reparse");
    assert_eq!(reparsed.time_zones, event.time_zones);
    assert_eq!(event_to_ical(&reparsed), drawn);
}

#[test]
fn vtimezone_observance_rdate_value_datetime_unsorted_and_duplicate_collapse() {
    let vtz = format!(
        "BEGIN:VTIMEZONE\r\n\
         TZID:{CUSTOM_TZID}\r\n\
         BEGIN:DAYLIGHT\r\n\
         DTSTART:20250330T020000\r\n\
         TZOFFSETFROM:+0100\r\n\
         TZOFFSETTO:+0200\r\n\
         RDATE;VALUE=DATE-TIME:20270328T020000,20260329T020000\r\n\
         RDATE:20260329T020000\r\n\
         END:DAYLIGHT\r\n\
         END:VTIMEZONE\r\n"
    );
    let event = ical_to_event(&wrap_event(&vtz)).expect("parse");
    let overrides = serde_json::to_value(&event.time_zones).expect("json")[CUSTOM_TZID]["daylight"]
        [0]["recurrenceOverrides"]
        .clone();
    assert_eq!(
        overrides,
        json!({
            "2026-03-29T02:00:00": {},
            "2027-03-28T02:00:00": {},
        })
    );

    let drawn = event_to_ical(&event);
    assert_eq!(
        lines_matching(&drawn, "RDATE:"),
        vec!["RDATE:20260329T020000", "RDATE:20270328T020000"]
    );
}

#[test]
fn vtimezone_observance_rdate_and_rrule_coexist_on_same_observance() {
    let vtz = format!(
        "BEGIN:VTIMEZONE\r\n\
         TZID:{CUSTOM_TZID}\r\n\
         BEGIN:DAYLIGHT\r\n\
         DTSTART:20200329T020000\r\n\
         TZOFFSETFROM:+0100\r\n\
         TZOFFSETTO:+0200\r\n\
         RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU;UNTIL=20250330T010000Z\r\n\
         RDATE:20260405T020000\r\n\
         TZNAME:HDT\r\n\
         END:DAYLIGHT\r\n\
         END:VTIMEZONE\r\n"
    );
    let event = ical_to_event(&wrap_event(&vtz)).expect("parse");
    let daylight =
        serde_json::to_value(&event.time_zones).expect("json")[CUSTOM_TZID]["daylight"][0].clone();

    assert!(daylight.get("recurrenceRules").is_some(), "{daylight}");
    assert_eq!(
        daylight.get("recurrenceOverrides"),
        Some(&json!({"2026-04-05T02:00:00": {}})),
        "{daylight}"
    );

    let drawn = event_to_ical(&event);
    assert!(
        drawn.contains("RRULE:FREQ=YEARLY;UNTIL=20250330T010000Z;BYDAY=-1SU;BYMONTH=3\r\n"),
        "{drawn}"
    );
    assert!(drawn.contains("RDATE:20260405T020000\r\n"), "{drawn}");
    assert_eq!(
        ical_to_event(&drawn).expect("reparse").time_zones,
        event.time_zones
    );
}

#[test]
fn vtimezone_observance_utc_rdate_converts_using_offset_from_and_agrees_with_zone_offset_at() {
    // 2026-03-29T01:00:00Z with TZOFFSETFROM:+0100 is 2026-03-29T02:00:00 local.
    let vtz = format!(
        "BEGIN:VTIMEZONE\r\n\
         TZID:{CUSTOM_TZID}\r\n\
         BEGIN:STANDARD\r\n\
         DTSTART:20241027T030000\r\n\
         TZOFFSETFROM:+0200\r\n\
         TZOFFSETTO:+0100\r\n\
         RDATE:20251026T030000\r\n\
         END:STANDARD\r\n\
         BEGIN:DAYLIGHT\r\n\
         DTSTART:20250330T020000\r\n\
         TZOFFSETFROM:+0100\r\n\
         TZOFFSETTO:+0200\r\n\
         RDATE:20260329T010000Z\r\n\
         END:DAYLIGHT\r\n\
         END:VTIMEZONE\r\n"
    );
    let ics = wrap_event(&vtz);
    let event = ical_to_event(&ics).expect("parse");
    let overrides = serde_json::to_value(&event.time_zones).expect("json")[CUSTOM_TZID]["daylight"]
        [0]["recurrenceOverrides"]
        .clone();
    assert_eq!(overrides, json!({"2026-03-29T02:00:00": {}}));

    // Exported VTIMEZONE uses RFC 5545 local time relative to TZOFFSETFROM.
    let drawn = event_to_ical(&event);
    assert!(drawn.contains("RDATE:20260329T020000\r\n"), "{drawn}");

    // zone::offset_at must interpret the UTC RDATE at 01:00:00Z (not 00:00:00Z).
    let parsed = parse_ical(&ics).expect("parse ical");
    let vtz_comp = parsed
        .components
        .iter()
        .find(|c| c.component_type.as_str().eq_ignore_ascii_case("VTIMEZONE"))
        .expect("vtimezone");
    let obs: Vec<_> = vtz_comp
        .component_ids
        .iter()
        .filter_map(|id| parsed.components.get(*id as usize))
        .collect();
    assert_eq!(
        zone_offset_at(&obs, "2026-03-29T00:59:59"),
        Some(3600),
        "before 01:00:00Z must still be standard +0100"
    );
    assert_eq!(
        zone_offset_at(&obs, "2026-03-29T01:00:00"),
        Some(7200),
        "at 01:00:00Z must switch to daylight +0200"
    );

    // Negative offset crossing a year boundary: 1973-01-01T02:00:00Z at -0500 is 1972-12-31T21:00:00.
    let vtz_neg = format!(
        "BEGIN:VTIMEZONE\r\n\
         TZID:{CUSTOM_TZID}\r\n\
         BEGIN:DAYLIGHT\r\n\
         DTSTART:19700426T020000\r\n\
         TZOFFSETFROM:-0500\r\n\
         TZOFFSETTO:-0400\r\n\
         RDATE:19730101T020000Z\r\n\
         END:DAYLIGHT\r\n\
         END:VTIMEZONE\r\n"
    );
    let neg_event = ical_to_event(&wrap_event(&vtz_neg)).expect("parse");
    let neg_overrides = serde_json::to_value(&neg_event.time_zones).expect("json")[CUSTOM_TZID]
        ["daylight"][0]["recurrenceOverrides"]
        .clone();
    assert_eq!(neg_overrides, json!({"1972-12-31T21:00:00": {}}));
}

#[test]
fn vtimezone_observance_invalid_rdate_costs_whole_zone_definition() {
    for bad_rdate in [
        // Period syntax is invalid for a zero-duration timezone transition.
        "RDATE;VALUE=PERIOD:20260329T020000/PT1H",
        "RDATE;VALUE=PERIOD:20260329T020000/20260329T030000",
        // DATE-only values are forbidden by RFC 5545 Section 3.6.5.
        "RDATE;VALUE=DATE:20260329",
        "RDATE:20260329",
        // TZID on a VTIMEZONE observance RDATE is forbidden by RFC 5545 Section 3.6.5.
        "RDATE;TZID=Europe/Berlin:20260329T020000",
        // Impossible calendar date.
        "RDATE:20260230T020000",
        // Second value in a list is broken (must not silently keep only the first).
        "RDATE:20260329T020000,20260230T020000",
        // Empty RDATE value.
        "RDATE:",
        // Unparseable garbage.
        "RDATE:not-a-timestamp",
        // UTC timestamp that overflows the 4-digit year range when shifted by TZOFFSETFROM.
        "RDATE:00000101T000000Z",
    ] {
        let offset_from = if bad_rdate.contains("00000101") {
            "-0500"
        } else {
            "+0100"
        };
        let vtz = format!(
            "BEGIN:VTIMEZONE\r\n\
             TZID:{CUSTOM_TZID}\r\n\
             BEGIN:DAYLIGHT\r\n\
             DTSTART:20250330T020000\r\n\
             TZOFFSETFROM:{offset_from}\r\n\
             TZOFFSETTO:+0200\r\n\
             {bad_rdate}\r\n\
             END:DAYLIGHT\r\n\
             END:VTIMEZONE\r\n"
        );
        let ics = wrap_event(&vtz);
        let event = ical_to_event(&ics).expect("parse event with broken vtimezone RDATE");

        assert_eq!(
            event.time_zone.as_deref(),
            Some(CUSTOM_TZID),
            "{bad_rdate}: identifier should remain so callers see an undefined zone"
        );
        assert_eq!(
            event.time_zones, None,
            "{bad_rdate}: malformed observance RDATE must drop the whole zone definition"
        );
        assert!(!maps_time_zone(&event), "{bad_rdate}");
    }
}

#[test]
fn server_timezone_rule_recurrence_overrides_export_to_vtimezone_rdate_lines() {
    let definition = json!({
        "@type": "TimeZone",
        "tzId": CUSTOM_TZID,
        "standard": [{
            "@type": "TimeZoneRule",
            "start": "2024-10-27T03:00:00",
            "offsetFrom": "+0200",
            "offsetTo": "+0100",
            "recurrenceOverrides": {
                "2026-10-25T03:00:00.000": {},
                "2025-10-26T03:00:00": {},
            },
            "names": {"HST": true},
        }],
        "daylight": [{
            "@type": "TimeZoneRule",
            "start": "2025-03-30T02:00:00",
            "offsetFrom": "+0100",
            "offsetTo": "+0200",
            "recurrenceOverrides": {
                "2026-03-29T02:00:00": {},
            },
            "names": {"HDT": true},
        }],
    });

    let event = event_with_zone(definition);
    assert!(maps_time_zone(&event));

    let ics = event_to_ical(&event);
    assert!(ics.contains("BEGIN:VTIMEZONE\r\n"), "{ics}");
    assert_eq!(
        lines_matching(&ics, "RDATE:"),
        vec![
            "RDATE:20251026T030000",
            "RDATE:20261025T030000",
            "RDATE:20260329T020000",
        ],
        "{ics}"
    );
}

#[test]
fn server_timezone_rule_invalid_recurrence_overrides_are_refused() {
    let base_rule = |overrides: Value| {
        json!({
            "@type": "TimeZoneRule",
            "start": "2025-03-30T02:00:00",
            "offsetFrom": "+0100",
            "offsetTo": "+0200",
            "recurrenceOverrides": overrides,
        })
    };

    // Empty object and null are valid (no RDATE lines).
    assert!(observance("DAYLIGHT", &base_rule(json!({}))).is_some());
    assert!(observance("DAYLIGHT", &base_rule(Value::Null)).is_some());

    // RFC 8984 Section 4.7.2 requires every patch object to be `{}` and every key
    // to be a valid LocalDateTime.
    for bad_overrides in [
        json!(["2026-03-29T02:00:00"]),
        json!("2026-03-29T02:00:00"),
        json!(true),
        json!({"2026-03-29T02:00:00": {"excluded": true}}),
        json!({"2026-03-29T02:00:00": {"offsetTo": "+0300"}}),
        json!({"2026-03-29T02:00:00": null}),
        json!({"2026-03-29T02:00:00": true}),
        json!({"2026-03-29T02:00:00Z": {}}),
        json!({"2026-02-30T02:00:00": {}}),
        json!({"not-a-date": {}}),
    ] {
        let rule = base_rule(bad_overrides.clone());
        assert!(
            observance("DAYLIGHT", &rule).is_none(),
            "bad recurrenceOverrides must refuse observance: {bad_overrides}"
        );
        let tz = json!({
            "@type": "TimeZone",
            "tzId": CUSTOM_TZID,
            "daylight": [rule],
        });
        assert!(
            vtimezone_of(CUSTOM_TZID, &tz).is_none(),
            "bad recurrenceOverrides must refuse whole VTIMEZONE: {bad_overrides}"
        );
    }
}

#[test]
fn zone_offset_at_refuses_invalid_observance_rdates_and_matches_rdate_dst_duration() {
    for bad_rdate in [
        "RDATE;VALUE=DATE:20260329",
        "RDATE;TZID=Europe/Berlin:20260329T020000",
        "RDATE:",
    ] {
        let vtz = format!(
            "BEGIN:VTIMEZONE\r\n\
             TZID:{CUSTOM_TZID}\r\n\
             BEGIN:STANDARD\r\n\
             DTSTART:20241027T030000\r\n\
             TZOFFSETFROM:+0200\r\n\
             TZOFFSETTO:+0100\r\n\
             END:STANDARD\r\n\
             BEGIN:DAYLIGHT\r\n\
             DTSTART:20250330T020000\r\n\
             TZOFFSETFROM:+0100\r\n\
             TZOFFSETTO:+0200\r\n\
             {bad_rdate}\r\n\
             END:DAYLIGHT\r\n\
             END:VTIMEZONE\r\n"
        );
        let parsed = parse_ical(&wrap_event(&vtz)).expect("parse");
        let vtz_comp = parsed
            .components
            .iter()
            .find(|c| c.component_type.as_str().eq_ignore_ascii_case("VTIMEZONE"))
            .expect("vtimezone");
        let obs: Vec<_> = vtz_comp
            .component_ids
            .iter()
            .filter_map(|id| parsed.components.get(*id as usize))
            .collect();
        assert_eq!(
            zone_offset_at(&obs, "2026-06-15T10:00:00"),
            None,
            "{bad_rdate} must be refused by zone_offset_at"
        );
    }

    // Event crossing a custom VTIMEZONE spring-forward transition defined via RDATE:
    // 2026-03-29T01:30 (+0100 = 00:30Z) to 2026-03-29T03:30 (+0200 = 01:30Z) is PT1H.
    let ics = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         {}\
         BEGIN:VEVENT\r\n\
         UID:tz-rdate-dst-span\r\n\
         SUMMARY:Across RDATE DST\r\n\
         DTSTART;TZID={CUSTOM_TZID}:20260329T013000\r\n\
         DTEND;TZID={CUSTOM_TZID}:20260329T033000\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n",
        rdate_only_vtimezone()
    );
    let event = ical_to_event(&ics).expect("parse");
    assert_eq!(event.duration.as_deref(), Some("PT1H"));
    let tz_json = serde_json::to_value(&event.time_zones).expect("json");
    assert_eq!(
        tz_json[CUSTOM_TZID]["daylight"][0]["recurrenceOverrides"]["2026-03-29T02:00:00"],
        json!({})
    );
}
