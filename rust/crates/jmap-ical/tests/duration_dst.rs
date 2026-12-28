// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Duration calculation from `DTSTART` and `DTEND` (and `RDATE;VALUE=PERIOD`)
//! across daylight-saving transitions and across different time zones, using
//! the document's `VTIMEZONE` definitions (RFC 8984 Section 1.4.6; RFC 5545
//! Sections 3.3.5, 3.6.5, and 3.8.2.2).

use jmap_ical::{
    ends_after_on_the_wall_clock, event_to_ical, ical_to_event,
    occurrence_ends_after_on_the_wall_clock,
};
use serde_json::json;

const BERLIN_VTIMEZONE: &str = "BEGIN:VTIMEZONE\r\n\
    TZID:Europe/Berlin\r\n\
    BEGIN:STANDARD\r\n\
    DTSTART:19701025T030000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n\
    TZOFFSETFROM:+0200\r\n\
    TZOFFSETTO:+0100\r\n\
    TZNAME:CET\r\n\
    END:STANDARD\r\n\
    BEGIN:DAYLIGHT\r\n\
    DTSTART:19700329T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\n\
    TZOFFSETFROM:+0100\r\n\
    TZOFFSETTO:+0200\r\n\
    TZNAME:CEST\r\n\
    END:DAYLIGHT\r\n\
    END:VTIMEZONE\r\n";

const NEW_YORK_VTIMEZONE: &str = "BEGIN:VTIMEZONE\r\n\
    TZID:America/New_York\r\n\
    BEGIN:STANDARD\r\n\
    DTSTART:20071104T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\n\
    TZOFFSETFROM:-0400\r\n\
    TZOFFSETTO:-0500\r\n\
    TZNAME:EST\r\n\
    END:STANDARD\r\n\
    BEGIN:DAYLIGHT\r\n\
    DTSTART:20070311T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\n\
    TZOFFSETFROM:-0500\r\n\
    TZOFFSETTO:-0400\r\n\
    TZNAME:EDT\r\n\
    END:DAYLIGHT\r\n\
    END:VTIMEZONE\r\n";

const LOS_ANGELES_VTIMEZONE: &str = "BEGIN:VTIMEZONE\r\n\
    TZID:America/Los_Angeles\r\n\
    BEGIN:STANDARD\r\n\
    DTSTART:20071104T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\n\
    TZOFFSETFROM:-0700\r\n\
    TZOFFSETTO:-0800\r\n\
    TZNAME:PST\r\n\
    END:STANDARD\r\n\
    BEGIN:DAYLIGHT\r\n\
    DTSTART:20070311T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\n\
    TZOFFSETFROM:-0800\r\n\
    TZOFFSETTO:-0700\r\n\
    TZNAME:PDT\r\n\
    END:DAYLIGHT\r\n\
    END:VTIMEZONE\r\n";

const LORD_HOWE_VTIMEZONE: &str = "BEGIN:VTIMEZONE\r\n\
    TZID:Australia/Lord_Howe\r\n\
    BEGIN:STANDARD\r\n\
    DTSTART:20080406T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=4;BYDAY=1SU\r\n\
    TZOFFSETFROM:+1100\r\n\
    TZOFFSETTO:+1030\r\n\
    TZNAME:LHST\r\n\
    END:STANDARD\r\n\
    BEGIN:DAYLIGHT\r\n\
    DTSTART:20081005T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=1SU\r\n\
    TZOFFSETFROM:+1030\r\n\
    TZOFFSETTO:+1100\r\n\
    TZNAME:LHDT\r\n\
    END:DAYLIGHT\r\n\
    END:VTIMEZONE\r\n";

fn calendar(vtimezones: &str, vevent_body: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         {vtimezones}\
         BEGIN:VEVENT\r\n\
         UID:evt-1\r\n\
         {vevent_body}\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

#[test]
fn dtend_across_autumn_dst_fallback_counts_extra_hour() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20261025T010000\r\n\
         DTEND;TZID=Europe/Berlin:20261025T040000\r\n",
    );
    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.duration.as_deref(), Some("PT4H"));

    let out = event_to_ical(&event);
    assert!(out.contains("DURATION:PT4H\r\n"), "{out}");
    let roundtrip = ical_to_event(&out).unwrap();
    assert_eq!(roundtrip.duration.as_deref(), Some("PT4H"));
}

#[test]
fn dtend_across_spring_dst_forward_drops_skipped_hour() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260329T010000\r\n\
         DTEND;TZID=Europe/Berlin:20260329T040000\r\n",
    );
    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.duration.as_deref(), Some("PT2H"));
}

#[test]
fn dtend_across_dst_in_negative_offset_zone() {
    let fallback = calendar(
        NEW_YORK_VTIMEZONE,
        "DTSTART;TZID=America/New_York:20261101T003000\r\n\
         DTEND;TZID=America/New_York:20261101T023000\r\n",
    );
    assert_eq!(
        ical_to_event(&fallback).unwrap().duration.as_deref(),
        Some("PT3H")
    );

    let spring = calendar(
        NEW_YORK_VTIMEZONE,
        "DTSTART;TZID=America/New_York:20260308T013000\r\n\
         DTEND;TZID=America/New_York:20260308T033000\r\n",
    );
    assert_eq!(
        ical_to_event(&spring).unwrap().duration.as_deref(),
        Some("PT1H")
    );
}

#[test]
fn dtend_across_half_hour_dst_shift() {
    let spring = calendar(
        LORD_HOWE_VTIMEZONE,
        "DTSTART;TZID=Australia/Lord_Howe:20261004T010000\r\n\
         DTEND;TZID=Australia/Lord_Howe:20261004T040000\r\n",
    );
    assert_eq!(
        ical_to_event(&spring).unwrap().duration.as_deref(),
        Some("PT2H30M")
    );

    let fallback = calendar(
        LORD_HOWE_VTIMEZONE,
        "DTSTART;TZID=Australia/Lord_Howe:20260405T010000\r\n\
         DTEND;TZID=Australia/Lord_Howe:20260405T040000\r\n",
    );
    assert_eq!(
        ical_to_event(&fallback).unwrap().duration.as_deref(),
        Some("PT3H30M")
    );
}

#[test]
fn multiday_timed_event_across_dst_uses_exact_hours_not_nominal_days() {
    // 2026-10-24T10:00 CEST (+02:00, 08:00Z) to 2026-10-26T10:00 CET (+01:00, 09:00Z)
    // is 49 exact hours. P2DT1H would add 2 nominal days (49h) plus 1h = 50h.
    let fallback = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20261024T100000\r\n\
         DTEND;TZID=Europe/Berlin:20261026T100000\r\n",
    );
    assert_eq!(
        ical_to_event(&fallback).unwrap().duration.as_deref(),
        Some("PT49H")
    );

    // 2026-03-28T10:00 CET (+01:00, 09:00Z) to 2026-03-30T10:00 CEST (+02:00, 08:00Z)
    // is 47 exact hours. P1DT23H would add 1 nominal day (23h) plus 23h = 46h.
    let spring = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260328T100000\r\n\
         DTEND;TZID=Europe/Berlin:20260330T100000\r\n",
    );
    assert_eq!(
        ical_to_event(&spring).unwrap().duration.as_deref(),
        Some("PT47H")
    );
}

#[test]
fn all_day_date_event_across_dst_stays_nominal_days() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;VALUE=DATE:20261024\r\n\
         DTEND;VALUE=DATE:20261026\r\n",
    );
    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.duration.as_deref(), Some("P2D"));
    assert_eq!(event.show_without_time, Some(true));
}

#[test]
fn cross_zone_dtend_computes_exact_elapsed_duration() {
    // Flight: Berlin 10:00 (+02:00 = 08:00Z) to New York 12:30 (-04:00 = 16:30Z) = 8h30m.
    let zones = format!("{BERLIN_VTIMEZONE}{NEW_YORK_VTIMEZONE}");
    let east_to_west = calendar(
        &zones,
        "DTSTART;TZID=Europe/Berlin:20260601T100000\r\n\
         DTEND;TZID=America/New_York:20260601T123000\r\n",
    );
    assert_eq!(
        ical_to_event(&east_to_west).unwrap().duration.as_deref(),
        Some("PT8H30M")
    );

    // Westbound flight where DTEND wall clock (09:00) is earlier than DTSTART (10:00):
    // Berlin 10:00 (+02:00 = 08:00Z) to Los Angeles 09:00 (-07:00 = 16:00Z) = 8h.
    let la_zones = format!("{BERLIN_VTIMEZONE}{LOS_ANGELES_VTIMEZONE}");
    let westbound = calendar(
        &la_zones,
        "DTSTART;TZID=Europe/Berlin:20260601T100000\r\n\
         DTEND;TZID=America/Los_Angeles:20260601T090000\r\n",
    );
    assert_eq!(
        ical_to_event(&westbound).unwrap().duration.as_deref(),
        Some("PT8H")
    );

    // Invalid cross-zone interval whose UTC end is earlier than UTC start:
    // New York 10:00 (-04:00 = 14:00Z) to Berlin 15:00 (+02:00 = 13:00Z) = -1h -> None.
    let negative = calendar(
        &zones,
        "DTSTART;TZID=America/New_York:20260601T100000\r\n\
         DTEND;TZID=Europe/Berlin:20260601T150000\r\n",
    );
    assert_eq!(ical_to_event(&negative).unwrap().duration, None);
}

#[test]
fn mixed_zoned_and_utc_dtstart_dtend_computes_exact_duration() {
    // Zoned DTSTART (+02:00, 08:00Z) to UTC DTEND (10:00Z) = 2h.
    let zoned_to_utc = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260601T100000\r\n\
         DTEND:20260601T100000Z\r\n",
    );
    assert_eq!(
        ical_to_event(&zoned_to_utc).unwrap().duration.as_deref(),
        Some("PT2H")
    );

    // UTC DTSTART (08:00Z) to zoned DTEND (+02:00, 09:00Z) = 1h.
    let utc_to_zoned = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART:20260601T080000Z\r\n\
         DTEND;TZID=Europe/Berlin:20260601T110000\r\n",
    );
    assert_eq!(
        ical_to_event(&utc_to_zoned).unwrap().duration.as_deref(),
        Some("PT1H")
    );

    // Zoned DTSTART (+02:00, 08:00Z) to TZID=Etc/UTC DTEND (10:00Z, no Etc/UTC VTIMEZONE) = 2h.
    let zoned_to_etc_utc = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260601T100000\r\n\
         DTEND;TZID=Etc/UTC:20260601T100000\r\n",
    );
    assert_eq!(
        ical_to_event(&zoned_to_etc_utc)
            .unwrap()
            .duration
            .as_deref(),
        Some("PT2H")
    );
}

#[test]
fn ambiguous_fallback_and_gap_spring_times_follow_rfc_5545() {
    // RFC 5545 Section 3.3.5: a repeated local time resolves to its first occurrence (+02:00).
    // 01:00 CEST (23:00Z) to 02:30 CEST (00:30Z) = 1h30m.
    let into_fold = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20261025T010000\r\n\
         DTEND;TZID=Europe/Berlin:20261025T023000\r\n",
    );
    assert_eq!(
        ical_to_event(&into_fold).unwrap().duration.as_deref(),
        Some("PT1H30M")
    );

    // 02:30 CEST (00:30Z) to 03:30 CET (02:30Z) = 2h.
    let from_fold = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20261025T023000\r\n\
         DTEND;TZID=Europe/Berlin:20261025T033000\r\n",
    );
    assert_eq!(
        ical_to_event(&from_fold).unwrap().duration.as_deref(),
        Some("PT2H")
    );

    // RFC 5545 Section 3.3.5: a nonexistent gap local time uses the offset before the gap (+01:00).
    // 01:30 CET (00:30Z) to 02:30 (+01:00 = 01:30Z) = 1h.
    let into_gap = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260329T013000\r\n\
         DTEND;TZID=Europe/Berlin:20260329T023000\r\n",
    );
    assert_eq!(
        ical_to_event(&into_gap).unwrap().duration.as_deref(),
        Some("PT1H")
    );
}

#[test]
fn custom_and_libical_aliased_vtimezones_resolve_dst_duration() {
    let custom = BERLIN_VTIMEZONE.replace("TZID:Europe/Berlin", "TZID:/example.org/Custom_Berlin");
    let custom_ics = calendar(
        &custom,
        "DTSTART;TZID=/example.org/Custom_Berlin:20261025T010000\r\n\
         DTEND;TZID=/example.org/Custom_Berlin:20261025T040000\r\n",
    );
    assert_eq!(
        ical_to_event(&custom_ics).unwrap().duration.as_deref(),
        Some("PT4H")
    );

    let libical_tz = BERLIN_VTIMEZONE.replace(
        "TZID:Europe/Berlin\r\n",
        "TZID:/freeassociation.sourceforge.net/Europe/Berlin\r\nX-LIC-LOCATION:Europe/Berlin\r\n",
    );
    let aliased_ics = calendar(
        &libical_tz,
        "DTSTART;TZID=Europe/Berlin:20261025T010000\r\n\
         DTEND;TZID=Europe/Berlin:20261025T040000\r\n",
    );
    assert_eq!(
        ical_to_event(&aliased_ics).unwrap().duration.as_deref(),
        Some("PT4H")
    );
}

#[test]
fn detached_override_and_rdate_period_across_dst_compute_exact_duration() {
    let ics = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         {BERLIN_VTIMEZONE}\
         BEGIN:VEVENT\r\n\
         UID:series-1\r\n\
         DTSTART;TZID=Europe/Berlin:20261018T010000\r\n\
         DTEND;TZID=Europe/Berlin:20261018T040000\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         RDATE;VALUE=PERIOD;TZID=Europe/Berlin:20261025T010000/20261025T040000\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:series-1\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20261101T010000\r\n\
         DTSTART;TZID=Europe/Berlin:20261025T010000\r\n\
         DTEND;TZID=Europe/Berlin:20261025T040000\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.duration.as_deref(), Some("PT3H"));
    let overrides = event.recurrence_overrides.expect("overrides present");
    assert_eq!(
        overrides.get("2026-10-25T01:00:00"),
        Some(&json!({ "duration": "PT4H" }))
    );
    assert_eq!(
        overrides
            .get("2026-11-01T01:00:00")
            .and_then(|patch| patch.get("duration")),
        Some(&json!("PT4H"))
    );
}

#[test]
fn missing_vtimezone_falls_back_to_wall_clock_duration() {
    let ics = calendar(
        "",
        "DTSTART;TZID=Europe/Berlin:20261025T010000\r\n\
         DTEND;TZID=Europe/Berlin:20261025T040000\r\n",
    );
    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.duration.as_deref(), Some("PT3H"));
}

#[test]
fn an_end_on_the_wall_clock_matches_the_nominal_length_that_libical_added() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260328T120000\r\n\
         DTEND;TZID=Europe/Berlin:20260329T133015\r\n",
    );
    assert_eq!(
        ical_to_event(&ics).unwrap().duration.as_deref(),
        Some("PT24H30M15S")
    );

    for length in ["P1DT1H30M15S", "PT25H30M15S", "P0W1DT90M15S", "PT91815S"] {
        assert!(ends_after_on_the_wall_clock(&ics, length), "{length}");
    }
    for length in [
        "PT24H30M15S",
        "P1DT1H30M",
        "P1W",
        "P1D",
        "PT0S",
        "1D",
        "P1DT1H30M15X",
    ] {
        assert!(!ends_after_on_the_wall_clock(&ics, length), "{length}");
    }
}

#[test]
fn an_end_on_the_wall_clock_needs_the_zone_of_the_start_and_no_stated_duration() {
    let in_two_zones = calendar(
        &format!("{BERLIN_VTIMEZONE}{NEW_YORK_VTIMEZONE}"),
        "DTSTART;TZID=Europe/Berlin:20260328T120000\r\n\
         DTEND;TZID=America/New_York:20260329T120000\r\n",
    );
    assert!(!ends_after_on_the_wall_clock(&in_two_zones, "P1D"));

    let same_zone_in_other_case = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260328T120000\r\n\
         DTEND;TZID=europe/berlin:20260329T120000\r\n",
    );
    assert!(ends_after_on_the_wall_clock(
        &same_zone_in_other_case,
        "P1D"
    ));

    let stated = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260328T120000\r\n\
         DURATION:PT23H\r\n\
         DTEND;TZID=Europe/Berlin:20260329T120000\r\n",
    );
    assert!(!ends_after_on_the_wall_clock(&stated, "P1D"));

    let no_end = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260328T120000\r\n",
    );
    assert!(!ends_after_on_the_wall_clock(&no_end, "P1D"));
    assert!(!ends_after_on_the_wall_clock("not a calendar", "P1D"));
}

#[test]
fn an_end_on_the_wall_clock_is_read_from_the_series_not_from_an_occurrence() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260328T120000\r\n\
         DTEND;TZID=Europe/Berlin:20260329T120000\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\n",
    )
    .replacen(
        "BEGIN:VEVENT",
        "BEGIN:VEVENT\r\n\
         UID:evt-1\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20260404T120000\r\n\
         DTSTART;TZID=Europe/Berlin:20260404T120000\r\n\
         DTEND;TZID=Europe/Berlin:20260406T120000\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT",
        1,
    );
    assert!(ends_after_on_the_wall_clock(&ics, "P1D"));
    assert!(!ends_after_on_the_wall_clock(&ics, "P2D"));

    let occurrence = |id, length| occurrence_ends_after_on_the_wall_clock(&ics, id, length);
    assert!(occurrence("2026-04-04T12:00:00", "P2D"));
    assert!(!occurrence("2026-04-04T12:00:00", "P1D"));
    assert!(!occurrence("2026-04-11T12:00:00", "P2D"));
    assert!(!occurrence_ends_after_on_the_wall_clock(
        "not a calendar",
        "2026-04-04T12:00:00",
        "P2D"
    ));
}

#[test]
fn an_end_on_the_wall_clock_counts_a_week_as_seven_days() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "DTSTART;TZID=Europe/Berlin:20260325T120000\r\n\
         DTEND;TZID=Europe/Berlin:20260401T120000\r\n",
    );
    assert!(ends_after_on_the_wall_clock(&ics, "P1W"));
    assert!(ends_after_on_the_wall_clock(&ics, "P7D"));
    assert!(!ends_after_on_the_wall_clock(&ics, "P6D"));
}
