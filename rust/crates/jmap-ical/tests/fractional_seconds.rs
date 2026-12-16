// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fractional seconds on RFC 8984 `LocalDateTime` and `UTCDateTime` values.
//!
//! RFC 8984 Sections 1.4.4 and 1.4.5 permit fractional seconds (`.1*DIGIT`),
//! while RFC 5545 Section 3.3.5 `DATE-TIME` has whole-second resolution only.
//! Converting JSCalendar timestamps to iCalendar truncates valid fractional
//! seconds rather than dropping `DTSTART`, `VALARM`, `CREATED`, `DTSTAMP`,
//! `RRULE`, `VTIMEZONE`, or recurrence overrides.

use std::collections::BTreeMap;

use jmap_ical::event::{
    maps_alerts, maps_recurrence_override, maps_recurrence_rule, sends_recurrence_override,
    shows_without_time, to_ical_date_time, to_utc_date_time, unstateable_until, writable,
};
use jmap_ical::{event_to_ical, ical_to_event, scheduling_ical};
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::{Value, json};

fn unfolded(ics: &str) -> String {
    ics.replace("\r\n ", "")
}

fn has_line(ics: &str, expected: &str) -> bool {
    unfolded(ics).lines().any(|line| line == expected)
}

fn base_event() -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.id = Some("frac-1".into());
    event.title = Some("Fractional Test".to_owned());
    event.start = Some("2026-06-01T09:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event
}

#[test]
fn to_ical_date_time_truncates_valid_fractional_seconds_and_rejects_malformed() {
    for (input, expected) in [
        ("2026-06-01T09:00:00.0", Some("20260601T090000")),
        ("2026-06-01T09:00:00.000", Some("20260601T090000")),
        ("2026-06-01T09:00:00.5", Some("20260601T090000")),
        ("2026-06-01T09:00:00.123456789", Some("20260601T090000")),
        ("2024-02-29T23:59:60.999", Some("20240229T235960")),
        // Malformed fractions or dates must still fail.
        ("2026-06-01T09:00:00.", None),
        ("2026-06-01T09:00:00.5a", None),
        ("2026-06-01T09:00:00..5", None),
        ("2026-06-01T09:00:00.5.0", None),
        ("2026-06-01T09:00:00.500Z", None),
        ("2026-06-01T09:00:00.500+01:00", None),
        ("2026-06-01T09:00:.500", None),
        ("2026-02-29T09:00:00.000", None),
    ] {
        assert_eq!(
            to_ical_date_time(input).as_deref(),
            expected,
            "input: {input}"
        );
    }
}

#[test]
fn to_utc_date_time_truncates_valid_fractional_seconds_and_rejects_malformed() {
    for (input, expected) in [
        ("2026-06-01T09:00:00.0Z", Some("20260601T090000Z")),
        ("2026-06-01T09:00:00.000Z", Some("20260601T090000Z")),
        ("2026-06-01T09:00:00.5Z", Some("20260601T090000Z")),
        ("2026-06-01T09:00:00.123456789Z", Some("20260601T090000Z")),
        ("2026-06-01T09:00:00.500z", Some("20260601T090000Z")),
        // Malformed inputs must fail.
        ("2026-06-01T09:00:00.Z", None),
        ("2026-06-01T09:00:00.5aZ", None),
        ("2026-06-01T09:00:00.500", None),
        ("2026-06-01T09:00:00.500+00:00", None),
        ("2026-13-01T09:00:00.000Z", None),
    ] {
        assert_eq!(
            to_utc_date_time(input).as_deref(),
            expected,
            "input: {input}"
        );
    }
}

#[test]
fn event_with_fractional_start_created_and_updated_emits_dtstart_and_stamps() {
    let mut event = base_event();
    event.start = Some("2026-06-01T09:00:00.500".to_owned());
    event.created = Some("2026-05-01T08:00:00.123Z".to_owned());
    event.updated = Some("2026-05-02T10:15:30.456789Z".to_owned());

    let ics = event_to_ical(&event);
    assert!(
        has_line(&ics, "DTSTART;TZID=Europe/Berlin:20260601T090000"),
        "{ics}"
    );
    assert!(has_line(&ics, "CREATED:20260501T080000Z"), "{ics}");
    assert!(has_line(&ics, "DTSTAMP:20260502T101530Z"), "{ics}");
    assert!(has_line(&ics, "LAST-MODIFIED:20260502T101530Z"), "{ics}");

    let parsed = ical_to_event(&ics).expect("parse rendered event");
    assert_eq!(parsed.start.as_deref(), Some("2026-06-01T09:00:00"));
    assert_eq!(parsed.time_zone.as_deref(), Some("Europe/Berlin"));
}

#[test]
fn alerts_with_fractional_when_and_acknowledged_are_drawn_and_mapped() {
    let mut event = base_event();
    let alerts: BTreeMap<String, Value> = [
        (
            "a1".to_owned(),
            json!({
                "@type": "Alert",
                "action": "display",
                "trigger": {"@type": "AbsoluteTrigger", "when": "2026-06-01T06:45:00.000Z"},
                "acknowledged": "2026-06-01T06:46:12.345Z",
            }),
        ),
        (
            "a2".to_owned(),
            json!({
                "@type": "Alert",
                "action": "display",
                "trigger": {"@type": "AbsoluteTrigger", "when": "2026-06-01T06:50:00.500Z"},
            }),
        ),
    ]
    .into();
    event.alerts = Some(alerts);

    assert!(maps_alerts(&event), "fractional UTC alerts should map");
    let ics = event_to_ical(&event);
    assert!(
        has_line(&ics, "TRIGGER;VALUE=DATE-TIME:20260601T064500Z"),
        "{ics}"
    );
    assert!(has_line(&ics, "ACKNOWLEDGED:20260601T064612Z"), "{ics}");
    assert!(
        has_line(&ics, "TRIGGER;VALUE=DATE-TIME:20260601T065000Z"),
        "{ics}"
    );

    let parsed = ical_to_event(&ics).expect("parse rendered alerts");
    let parsed_alerts = parsed.alerts.expect("alerts survive round trip");
    assert_eq!(parsed_alerts.len(), 2);
    assert_eq!(
        parsed_alerts["a1"]["trigger"]["when"],
        json!("2026-06-01T06:45:00Z")
    );
    assert_eq!(
        parsed_alerts["a1"]["acknowledged"],
        json!("2026-06-01T06:46:12Z")
    );
    assert_eq!(
        parsed_alerts["a2"]["trigger"]["when"],
        json!("2026-06-01T06:50:00Z")
    );
}

#[test]
fn alerts_with_malformed_fraction_or_lowercase_z_stay_unmapped() {
    for bad in [
        "2026-06-01T06:45:00.Z",
        "2026-06-01T06:45:00.5aZ",
        "2026-06-01T06:45:00.500z",
        "2026-06-01T06:45:00.500",
    ] {
        let mut with_bad_when = base_event();
        with_bad_when.alerts = Some(
            [(
                "a1".to_owned(),
                json!({
                    "@type": "Alert",
                    "action": "display",
                    "trigger": {"@type": "AbsoluteTrigger", "when": bad},
                }),
            )]
            .into(),
        );
        assert!(!maps_alerts(&with_bad_when), "when={bad}");
        assert!(
            !event_to_ical(&with_bad_when).contains("BEGIN:VALARM"),
            "when={bad}"
        );

        let mut with_bad_ack = base_event();
        with_bad_ack.alerts = Some(
            [(
                "a1".to_owned(),
                json!({
                    "@type": "Alert",
                    "action": "display",
                    "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
                    "acknowledged": bad,
                }),
            )]
            .into(),
        );
        assert!(!maps_alerts(&with_bad_ack), "acknowledged={bad}");
        assert!(
            !event_to_ical(&with_bad_ack).contains("BEGIN:VALARM"),
            "acknowledged={bad}"
        );
    }
}

#[test]
fn rrule_until_and_vtimezone_observance_with_fractional_seconds_are_emitted() {
    let mut event = base_event();
    event.time_zone = Some("/example/Custom".to_owned());
    let mut rule = RecurrenceRule::default();
    rule.frequency = "weekly".to_owned();
    rule.until = Some("2026-06-29T09:00:00.500".to_owned());
    event.recurrence_rule = Some(rule.clone());
    event.time_zones = Some(
        [(
            "/example/Custom".to_owned(),
            json!({
                "@type": "TimeZone",
                "tzId": "/example/Custom",
                "standard": [{
                    "@type": "TimeZoneRule",
                    "start": "1970-01-01T00:00:00.000",
                    "offsetFrom": "+01:00",
                    "offsetTo": "+01:00",
                    "recurrenceRules": [{
                        "@type": "RecurrenceRule",
                        "frequency": "yearly",
                        "until": "2030-01-01T00:00:00.000"
                    }]
                }]
            }),
        )]
        .into(),
    );

    assert!(writable(&rule));
    assert!(maps_recurrence_rule(&rule));
    assert_eq!(unstateable_until(&rule), None);

    let ics = event_to_ical(&event);
    assert!(
        has_line(&ics, "RRULE:FREQ=WEEKLY;UNTIL=20260629T090000"),
        "{ics}"
    );
    assert!(has_line(&ics, "BEGIN:VTIMEZONE"), "{ics}");
    assert!(has_line(&ics, "TZID:/example/Custom"), "{ics}");
    assert!(has_line(&ics, "DTSTART:19700101T000000"), "{ics}");
    assert!(
        has_line(&ics, "RRULE:FREQ=YEARLY;UNTIL=20291231T230000Z"),
        "{ics}"
    );
}

#[test]
fn show_without_time_allows_zero_fraction_midnight_but_not_nonzero_fraction() {
    let mut zero_frac = CalendarEvent::default();
    zero_frac.id = Some("allday-zero".into());
    zero_frac.title = Some("Holiday".to_owned());
    zero_frac.start = Some("2026-06-01T00:00:00.000".to_owned());
    zero_frac.duration = Some("P1D".to_owned());
    zero_frac.show_without_time = Some(true);
    let mut zero_rule = RecurrenceRule::default();
    zero_rule.frequency = "daily".to_owned();
    zero_rule.until = Some("2026-06-05T00:00:00.000".to_owned());
    zero_frac.recurrence_rule = Some(zero_rule);

    assert!(shows_without_time(&zero_frac, "20260601T000000"));
    let zero_ics = event_to_ical(&zero_frac);
    assert!(
        has_line(&zero_ics, "DTSTART;VALUE=DATE:20260601"),
        "{zero_ics}"
    );
    assert!(
        has_line(&zero_ics, "RRULE:FREQ=DAILY;UNTIL=20260605"),
        "{zero_ics}"
    );

    // Half a second after midnight is not midnight: keep as timed DATE-TIME.
    let mut nonzero_start = zero_frac.clone();
    nonzero_start.start = Some("2026-06-01T00:00:00.500".to_owned());
    assert!(!shows_without_time(&nonzero_start, "20260601T000000"));
    let nonzero_ics = event_to_ical(&nonzero_start);
    assert!(
        has_line(&nonzero_ics, "DTSTART:20260601T000000"),
        "{nonzero_ics}"
    );

    // Non-zero fractional UNTIL is not midnight either.
    let mut nonzero_until = zero_frac.clone();
    if let Some(ref mut rule) = nonzero_until.recurrence_rule {
        rule.until = Some("2026-06-05T00:00:00.250".to_owned());
    }
    assert!(!shows_without_time(&nonzero_until, "20260601T000000"));

    // Non-zero fractional override id or start is not midnight either.
    let mut nonzero_override = zero_frac.clone();
    nonzero_override.recurrence_overrides = Some(
        [(
            "2026-06-02T00:00:00.500".to_owned(),
            json!({"excluded": true}),
        )]
        .into(),
    );
    assert!(!shows_without_time(&nonzero_override, "20260601T000000"));

    let mut nonzero_override_start = zero_frac;
    nonzero_override_start.recurrence_overrides = Some(
        [(
            "2026-06-02T00:00:00.000".to_owned(),
            json!({"start": "2026-06-03T00:00:00.500"}),
        )]
        .into(),
    );
    assert!(!shows_without_time(
        &nonzero_override_start,
        "20260601T000000"
    ));
}

#[test]
fn fractional_recurrence_overrides_render_and_nonzero_keys_guard_whole_map_save() {
    let mut event = base_event();
    let mut rule = RecurrenceRule::default();
    rule.frequency = "weekly".to_owned();
    rule.count = Some(5);
    event.recurrence_rule = Some(rule);

    let zero_key = "2026-06-08T09:00:00.000";
    let nonzero_key = "2026-06-15T09:00:00.500";
    let detached_key = "2026-06-22T09:00:00.000";
    let excluded = json!({"excluded": true});
    let renamed = json!({"title": "Moved Slot", "start": "2026-06-22T10:00:00.500"});

    event.recurrence_overrides = Some(
        [
            (zero_key.to_owned(), excluded.clone()),
            (nonzero_key.to_owned(), excluded.clone()),
            (detached_key.to_owned(), renamed.clone()),
        ]
        .into(),
    );

    // All three overrides render into iCalendar so Evolution displays them.
    let ics = event_to_ical(&event);
    assert!(
        has_line(
            &ics,
            "EXDATE;TZID=Europe/Berlin:20260608T090000,20260615T090000"
        ),
        "{ics}"
    );
    assert!(
        has_line(&ics, "RECURRENCE-ID;TZID=Europe/Berlin:20260622T090000"),
        "{ics}"
    );
    assert!(
        has_line(&ics, "DTSTART;TZID=Europe/Berlin:20260622T100000"),
        "{ics}"
    );

    // Zero-fraction override keys are safe for whole-map save; non-zero keys are guarded.
    assert!(maps_recurrence_override(&event, zero_key, &excluded));
    assert!(sends_recurrence_override(&event, zero_key, &excluded));
    assert!(maps_recurrence_override(&event, detached_key, &renamed));
    assert!(!maps_recurrence_override(&event, nonzero_key, &excluded));
    assert!(!sends_recurrence_override(&event, nonzero_key, &excluded));

    // Single-instance iTIP rendering also truncates a fractional recurrence_id cleanly.
    let itip = scheduling_ical(&event, "REQUEST", Some("2026-06-22T09:00:00.500"));
    assert!(
        has_line(&itip, "RECURRENCE-ID;TZID=Europe/Berlin:20260622T090000"),
        "{itip}"
    );
}
