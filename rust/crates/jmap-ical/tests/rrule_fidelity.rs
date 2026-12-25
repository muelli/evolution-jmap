// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for `RRULE` parsing fidelity and capability gating (RFC 5545 Section 3.3.10,
//! RFC 7529, RFC 8984 Section 4.3.3).
//!
//! Covers:
//! - `RSCALE` and `SKIP` preserved on read and gated properly by `maps_recurrence_rule`.
//! - Malformed or non-positive `COUNT` and `INTERVAL` preserved as refused `0` sentinels.
//! - Direct `RecurrenceRule` with `interval: Some(0)` or `count: Some(0)` rejected by
//!   `writable`, `rule_to_rrule`, and `maps_recurrence_rule`.
//! - Malformed `UNTIL` preserved verbatim without dropping trailing `RRULE` parts.
//! - Custom `VTIMEZONE` observance `RRULE`s with non-Gregorian or invalid bounds refused.

use jmap_ical::event::{
    Ends, Zoned, maps_time_zone, parse_ical, rrule_to_rule, rule_to_rrule, unstateable_until,
    writable, zone_offset_at,
};
use jmap_ical::{event_to_ical, ical_to_event, maps_recurrence_rule};
use jmap_proto::calendars::{NDay, RecurrenceRule};

fn event_ics(rrule: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:rrule-fidelity-1\r\n\
         DTSTART:20260115T090000\r\n\
         DURATION:PT1H\r\n\
         SUMMARY:Recurring\r\n\
         RRULE:{rrule}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

#[test]
fn rscale_is_preserved_lowercased_and_non_gregorian_rules_are_refused() {
    for (raw_scale, expected) in [
        ("CHINESE", "chinese"),
        ("Hebrew", "hebrew"),
        ("ISLAMIC-CIVIL", "islamic-civil"),
        ("UNKNOWN", "unknown"),
        ("", ""),
    ] {
        let ics = event_ics(&format!(
            "FREQ=YEARLY;RSCALE={raw_scale};BYMONTH=1;BYMONTHDAY=1"
        ));
        let event = ical_to_event(&ics).expect("parse event");
        let rule = event.recurrence_rule.as_ref().expect("rule present");

        assert_eq!(rule.frequency, "yearly", "{raw_scale}");
        assert_eq!(rule.rscale.as_deref(), Some(expected), "{raw_scale}");
        assert_eq!(rule.by_month.as_deref(), Some(&["1".to_owned()][..]));
        assert_eq!(rule.by_month_day.as_deref(), Some(&[1][..]));
        assert!(rule.extra.is_empty(), "{raw_scale}");
        assert!(
            !maps_recurrence_rule(rule),
            "non-Gregorian RSCALE={raw_scale} must fail maps_recurrence_rule"
        );
    }
}

#[test]
fn skip_is_preserved_lowercased_and_non_omit_rules_are_refused() {
    for (rrule, expected_scale, expected_skip) in [
        (
            "FREQ=MONTHLY;RSCALE=GREGORIAN;SKIP=BACKWARD;BYMONTHDAY=31",
            Some("gregorian"),
            "backward",
        ),
        (
            "FREQ=YEARLY;RSCALE=GREGORIAN;SKIP=FORWARD;BYMONTH=2;BYMONTHDAY=29",
            Some("gregorian"),
            "forward",
        ),
        ("FREQ=MONTHLY;SKIP=BACKWARD;BYMONTHDAY=31", None, "backward"),
        ("FREQ=MONTHLY;SKIP=UNKNOWN;BYMONTHDAY=31", None, "unknown"),
        ("FREQ=MONTHLY;SKIP=;BYMONTHDAY=31", None, ""),
    ] {
        let ics = event_ics(rrule);
        let event = ical_to_event(&ics).expect("parse event");
        let rule = event.recurrence_rule.as_ref().expect("rule present");

        assert_eq!(rule.rscale.as_deref(), expected_scale, "{rrule}");
        assert_eq!(rule.skip.as_deref(), Some(expected_skip), "{rrule}");
        assert!(
            !maps_recurrence_rule(rule),
            "non-omit SKIP in {rrule} must fail maps_recurrence_rule"
        );
    }
}

#[test]
fn explicit_default_gregorian_and_omit_are_accepted_and_non_canonical_case_rejected() {
    let ics = event_ics("FREQ=YEARLY;RSCALE=GREGORIAN;SKIP=OMIT;BYMONTH=1");
    let event = ical_to_event(&ics).expect("parse event");
    let rule = event.recurrence_rule.as_ref().expect("rule present");
    assert_eq!(rule.rscale.as_deref(), Some("gregorian"));
    assert_eq!(rule.skip.as_deref(), Some("omit"));
    assert!(
        maps_recurrence_rule(rule),
        "default rscale=gregorian and skip=omit must map cleanly"
    );

    let drawn = event_to_ical(&event);
    assert!(
        drawn.contains("RRULE:FREQ=YEARLY;BYMONTH=1\r\n"),
        "default rscale and skip are omitted on write: {drawn}"
    );

    let mut upper_scale = RecurrenceRule::new("yearly");
    upper_scale.rscale = Some("GREGORIAN".to_owned());
    assert!(
        !maps_recurrence_rule(&upper_scale),
        "non-canonical uppercase rscale violates RFC 8984"
    );

    let mut upper_skip = RecurrenceRule::new("yearly");
    upper_skip.skip = Some("OMIT".to_owned());
    assert!(
        !maps_recurrence_rule(&upper_skip),
        "non-canonical uppercase skip violates RFC 8984"
    );
}

#[test]
fn malformed_and_non_positive_count_becomes_refused_sentinel_not_infinite() {
    for raw_count in ["abc", "0", "-5", "", "+5", "99999999999999"] {
        let ics = event_ics(&format!("FREQ=DAILY;COUNT={raw_count};BYDAY=MO"));
        let event = ical_to_event(&ics).expect("parse event");
        let rule = event.recurrence_rule.as_ref().expect("rule present");

        assert_eq!(
            rule.count,
            Some(0),
            "COUNT={raw_count} must map to refused sentinel Some(0), never None"
        );
        assert_eq!(
            rule.by_day.as_deref(),
            Some(&[NDay::new("mo")][..]),
            "parts after COUNT={raw_count} must survive"
        );
        assert!(
            !writable(rule),
            "COUNT={raw_count} sentinel must fail writable"
        );
        assert!(
            !maps_recurrence_rule(rule),
            "COUNT={raw_count} sentinel must fail maps_recurrence_rule"
        );
        assert_eq!(
            rule_to_rrule(rule, Ends::In(Zoned::named(None)), false),
            None,
            "rule with count=0 must never emit an unbounded or COUNT=0 RRULE"
        );
    }
}

#[test]
fn malformed_and_non_positive_interval_becomes_refused_sentinel() {
    for raw_interval in ["abc", "0", "-10", "", "+2", "99999999999999"] {
        let ics = event_ics(&format!("FREQ=DAILY;INTERVAL={raw_interval};COUNT=4"));
        let event = ical_to_event(&ics).expect("parse event");
        let rule = event.recurrence_rule.as_ref().expect("rule present");

        assert_eq!(
            rule.interval,
            Some(0),
            "INTERVAL={raw_interval} must map to refused sentinel Some(0), never None or abs"
        );
        assert_eq!(
            rule.count,
            Some(4),
            "parts after INTERVAL={raw_interval} must survive"
        );
        assert!(
            !writable(rule),
            "INTERVAL={raw_interval} sentinel must fail writable"
        );
        assert!(
            !maps_recurrence_rule(rule),
            "INTERVAL={raw_interval} sentinel must fail maps_recurrence_rule"
        );
        assert_eq!(
            rule_to_rrule(rule, Ends::In(Zoned::named(None)), false),
            None,
            "rule with interval=0 must not be written"
        );
    }

    // Large valid intervals (> u16::MAX) survive raw RRULE parsing instead of
    // wrapping in calcard's u16 field.
    let large = ical_to_event(&event_ics("FREQ=DAILY;INTERVAL=65536;COUNT=2"))
        .expect("parse large interval");
    let rule = large.recurrence_rule.as_ref().expect("rule present");
    assert_eq!(rule.interval, Some(65536));
    assert_eq!(rule.count, Some(2));
    assert!(maps_recurrence_rule(rule));
}

#[test]
fn direct_zero_interval_and_count_fail_writable_and_maps_recurrence_rule() {
    let zero_interval = RecurrenceRule::new("daily").with_interval(0);
    assert!(!writable(&zero_interval));
    assert!(!maps_recurrence_rule(&zero_interval));
    assert_eq!(
        rule_to_rrule(&zero_interval, Ends::In(Zoned::named(None)), false),
        None
    );

    let zero_count = RecurrenceRule::new("daily").with_count(0);
    assert!(!writable(&zero_count));
    assert!(!maps_recurrence_rule(&zero_count));
    assert_eq!(
        rule_to_rrule(&zero_count, Ends::In(Zoned::named(None)), false),
        None
    );
}

#[test]
fn malformed_until_is_preserved_verbatim_without_dropping_trailing_parts() {
    let ics = event_ics("FREQ=DAILY;UNTIL=whenever;BYMONTH=4;BYDAY=MO");
    let event = ical_to_event(&ics).expect("parse event");
    let rule = event.recurrence_rule.as_ref().expect("rule present");

    assert_eq!(rule.frequency, "daily");
    assert_eq!(rule.until.as_deref(), Some("whenever"));
    assert_eq!(rule.by_month.as_deref(), Some(&["4".to_owned()][..]));
    assert_eq!(rule.by_day.as_deref(), Some(&[NDay::new("mo")][..]));
    assert_eq!(unstateable_until(rule), Some("whenever"));
    assert!(!writable(rule));
    assert!(!maps_recurrence_rule(rule));

    let direct = rrule_to_rule("FREQ=DAILY;UNTIL=;COUNT=5", Ends::In(Zoned::named(None)))
        .expect("rule present");
    assert_eq!(direct.until.as_deref(), Some(""));
    assert_eq!(direct.count, Some(5));
    assert_eq!(unstateable_until(&direct), Some(""));
    assert!(!writable(&direct));
    assert!(!maps_recurrence_rule(&direct));
}

#[test]
fn folded_rrule_and_leading_zero_bymonth_and_trailing_semicolon_stay_valid() {
    let ics = "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:rrule-folded\r\n\
         DTSTART:20260115T090000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=YEARLY;\r\n \
          BYMONTH=03,12;\r\n \
          COUNT=5;\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n";

    let event = ical_to_event(ics).expect("parse folded rrule");
    let rule = event.recurrence_rule.as_ref().expect("rule present");
    assert_eq!(rule.frequency, "yearly");
    assert_eq!(
        rule.by_month.as_deref(),
        Some(&["3".to_owned(), "12".to_owned()][..])
    );
    assert_eq!(rule.count, Some(5));
    assert!(maps_recurrence_rule(rule));
}

#[test]
fn vtimezone_observance_refuses_non_gregorian_or_malformed_rrule() {
    for bad_rrule in [
        "FREQ=YEARLY;RSCALE=HEBREW;BYMONTH=3;BYDAY=-1SU",
        "FREQ=YEARLY;RSCALE=GREGORIAN;SKIP=BACKWARD;BYMONTH=3;BYDAY=-1SU",
        "FREQ=YEARLY;RSCALE=GREGORIAN;BYMONTH=3;BYDAY=-1SU",
        "FREQ=YEARLY;SKIP=OMIT;BYMONTH=3;BYDAY=-1SU",
        "FREQ=YEARLY;BYMONTH03;BYDAY=2SU",
        "FREQ=YEARLY;BYMONTH=3;BYDAY=2SU;X-FOO=1",
        "FREQ=YEARLY;BYMONTH=bad;BYMONTH=3;BYDAY=2SU",
        "FREQ=YEARLY;INTERVAL=0;BYMONTH=3;BYDAY=-1SU",
        "FREQ=YEARLY;COUNT=0;BYMONTH=3;BYDAY=-1SU",
        "FREQ=YEARLY;COUNT=abc;BYMONTH=3;BYDAY=-1SU",
        "FREQ=YEARLY;UNTIL=whenever;BYMONTH=3;BYDAY=-1SU",
    ] {
        let ics = format!(
            "BEGIN:VCALENDAR\r\n\
             VERSION:2.0\r\n\
             PRODID:-//Test//EN\r\n\
             BEGIN:VTIMEZONE\r\n\
             TZID:/example.com/Bad-Rule\r\n\
             BEGIN:STANDARD\r\n\
             DTSTART:19701025T030000\r\n\
             TZOFFSETFROM:+0200\r\n\
             TZOFFSETTO:+0100\r\n\
             RRULE:{bad_rrule}\r\n\
             END:STANDARD\r\n\
             END:VTIMEZONE\r\n\
             BEGIN:VEVENT\r\n\
             UID:tz-bad-rrule\r\n\
             DTSTART;TZID=/example.com/Bad-Rule:20260601T090000\r\n\
             DURATION:PT1H\r\n\
             END:VEVENT\r\n\
             END:VCALENDAR\r\n"
        );
        let event = ical_to_event(&ics).expect("parse event");
        assert_eq!(
            event.time_zones, None,
            "custom VTIMEZONE with {bad_rrule} must not be stored"
        );
        assert!(
            !maps_time_zone(&event),
            "event referencing rejected custom zone must fail maps_time_zone ({bad_rrule})"
        );

        let parsed = parse_ical(&ics).expect("parse calendar");
        let observances: Vec<_> = parsed
            .components
            .iter()
            .filter(|c| matches!(c.component_type.as_str(), "STANDARD" | "DAYLIGHT"))
            .collect();
        assert_eq!(
            zone_offset_at(&observances, "2026-06-01T09:00:00"),
            None,
            "zone evaluator must refuse observance with {bad_rrule}"
        );
    }
}
