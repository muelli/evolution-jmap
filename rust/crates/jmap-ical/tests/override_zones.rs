// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Conversion of `EXDATE`, `RDATE`, and `RECURRENCE-ID` timestamps into the
//! series's `timeZone` when they carry UTC `Z` or a different `TZID`
//! (RFC 8984 Section 4.3.5; RFC 5545 Sections 3.8.4.4, 3.8.5.1, and 3.8.5.2).

use jmap_ical::{event_to_ical, ical_to_event, read_occurrences, read_occurrences_in};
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

const KIRITIMATI_VTIMEZONE: &str = "BEGIN:VTIMEZONE\r\n\
    TZID:/example.org/Plus14\r\n\
    BEGIN:STANDARD\r\n\
    DTSTART:19950101T000000\r\n\
    TZOFFSETFROM:+1400\r\n\
    TZOFFSETTO:+1400\r\n\
    TZNAME:LINT\r\n\
    END:STANDARD\r\n\
    END:VTIMEZONE\r\n";

const NIUE_VTIMEZONE: &str = "BEGIN:VTIMEZONE\r\n\
    TZID:/example.org/Minus11\r\n\
    BEGIN:STANDARD\r\n\
    DTSTART:19700101T000000\r\n\
    TZOFFSETFROM:-1100\r\n\
    TZOFFSETTO:-1100\r\n\
    TZNAME:NUT\r\n\
    END:STANDARD\r\n\
    END:VTIMEZONE\r\n";

fn calendar(vtimezones: &str, vevents: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         {vtimezones}\
         {vevents}\
         END:VCALENDAR\r\n"
    )
}

#[test]
fn utc_exdate_on_zoned_series_converts_to_series_local_time() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:exdate-utc-1\r\n\
         SUMMARY:Weekly Standup\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\n\
         EXDATE:20260122T090000Z\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.get("2026-01-22T10:00:00"),
        Some(&json!({"excluded": true})),
        "UTC EXDATE must map to Berlin local time 10:00, got: {overrides:?}"
    );
    assert_eq!(overrides.len(), 1, "{overrides:?}");
}

#[test]
fn utc_exdate_list_across_winter_and_summer_dst_uses_per_instant_offset() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:exdate-dst-list\r\n\
         SUMMARY:Year-Round Weekly\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY\r\n\
         EXDATE:20260122T090000Z,20260716T080000Z\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.get("2026-01-22T10:00:00"),
        Some(&json!({"excluded": true})),
        "winter CET (+01:00): {overrides:?}"
    );
    assert_eq!(
        overrides.get("2026-07-16T10:00:00"),
        Some(&json!({"excluded": true})),
        "summer CEST (+02:00): {overrides:?}"
    );
    assert_eq!(overrides.len(), 2, "{overrides:?}");
}

#[test]
fn cross_zone_exdate_converts_between_different_vtimezones() {
    let ics = calendar(
        &format!("{BERLIN_VTIMEZONE}{NEW_YORK_VTIMEZONE}"),
        "BEGIN:VEVENT\r\n\
         UID:exdate-cross-zone\r\n\
         SUMMARY:Cross-Zone Standup\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\n\
         EXDATE;TZID=America/New_York:20260122T040000\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.get("2026-01-22T10:00:00"),
        Some(&json!({"excluded": true})),
        "04:00 EST (-05:00) is 09:00Z is 10:00 CET (+01:00), got: {overrides:?}"
    );
    assert_eq!(overrides.len(), 1, "{overrides:?}");
}

#[test]
fn zoned_exdate_on_utc_series_converts_to_utc() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:exdate-on-utc\r\n\
         SUMMARY:UTC Series\r\n\
         DTSTART:20260115T090000Z\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\n\
         EXDATE;TZID=Europe/Berlin:20260122T100000\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.time_zone.as_deref(), Some("Etc/UTC"));
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.get("2026-01-22T09:00:00"),
        Some(&json!({"excluded": true})),
        "10:00 CET (+01:00) must map to 09:00 UTC, got: {overrides:?}"
    );
    assert_eq!(overrides.len(), 1, "{overrides:?}");
}

#[test]
fn utc_and_cross_zone_rdate_and_rdate_period_convert_to_series_local_time() {
    let ics = calendar(
        &format!("{BERLIN_VTIMEZONE}{NEW_YORK_VTIMEZONE}"),
        "BEGIN:VEVENT\r\n\
         UID:rdate-zones\r\n\
         SUMMARY:Workshop\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=2\r\n\
         RDATE:20260125T090000Z\r\n\
         RDATE;VALUE=PERIOD:20260126T090000Z/20260126T110000Z\r\n\
         RDATE;VALUE=PERIOD;TZID=America/New_York:20260127T040000/PT3H\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(overrides.get("2026-01-25T10:00:00"), Some(&json!({})));
    assert_eq!(
        overrides.get("2026-01-26T10:00:00"),
        Some(&json!({"duration": "PT2H"}))
    );
    assert_eq!(
        overrides.get("2026-01-27T10:00:00"),
        Some(&json!({"duration": "PT3H"}))
    );
    assert_eq!(overrides.len(), 3, "{overrides:?}");
}

#[test]
fn utc_recurrence_id_on_zoned_series_matches_occurrence_without_spurious_start() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:recid-utc\r\n\
         SUMMARY:Team Sync\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:recid-utc\r\n\
         RECURRENCE-ID:20260122T090000Z\r\n\
         SUMMARY:Renamed Sync\r\n\
         DTSTART;TZID=Europe/Berlin:20260122T100000\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:recid-utc\r\n\
         RECURRENCE-ID:20260129T090000Z\r\n\
         SUMMARY:Team Sync\r\n\
         DTSTART;TZID=Europe/Berlin:20260129T113000\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.get("2026-01-22T10:00:00"),
        Some(&json!({"title": "Renamed Sync"})),
        "title-only edit must not emit a spurious start patch, got: {overrides:?}"
    );
    assert_eq!(
        overrides.get("2026-01-29T10:00:00"),
        Some(&json!({"start": "2026-01-29T11:30:00"})),
        "rescheduled occurrence must key on 10:00 Berlin and patch start, got: {overrides:?}"
    );
    assert_eq!(overrides.len(), 2, "{overrides:?}");
}

#[test]
fn cross_zone_recurrence_id_on_zoned_and_utc_series() {
    let zoned_series = calendar(
        &format!("{BERLIN_VTIMEZONE}{NEW_YORK_VTIMEZONE}"),
        "BEGIN:VEVENT\r\n\
         UID:recid-cross\r\n\
         SUMMARY:Planning\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:recid-cross\r\n\
         RECURRENCE-ID;TZID=America/New_York:20260122T040000\r\n\
         SUMMARY:Planning (NY)\r\n\
         DTSTART;TZID=Europe/Berlin:20260122T100000\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n",
    );
    let event = ical_to_event(&zoned_series).unwrap();
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.get("2026-01-22T10:00:00"),
        Some(&json!({"title": "Planning (NY)"})),
        "{overrides:?}"
    );

    let utc_series = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:recid-utc-series\r\n\
         SUMMARY:Global Sync\r\n\
         DTSTART:20260115T090000Z\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:recid-utc-series\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20260122T100000\r\n\
         SUMMARY:Global Sync (Updated)\r\n\
         DTSTART:20260122T090000Z\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n",
    );
    let utc_event = ical_to_event(&utc_series).unwrap();
    let utc_overrides = utc_event
        .recurrence_overrides
        .expect("override map present");
    assert_eq!(
        utc_overrides.get("2026-01-22T09:00:00"),
        Some(&json!({"title": "Global Sync (Updated)"})),
        "{utc_overrides:?}"
    );
}

#[test]
fn conversion_handles_midnight_year_boundary_and_25_hour_date_line_shift() {
    let new_year_forward = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:ny-forward\r\n\
         SUMMARY:Midnight Watch\r\n\
         DTSTART;TZID=Europe/Berlin:20260101T003000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=DAILY;COUNT=2\r\n\
         EXDATE:20251231T233000Z\r\n\
         END:VEVENT\r\n",
    );
    let forward_overrides = ical_to_event(&new_year_forward)
        .unwrap()
        .recurrence_overrides
        .unwrap();
    assert_eq!(
        forward_overrides.get("2026-01-01T00:30:00"),
        Some(&json!({"excluded": true})),
        "{forward_overrides:?}"
    );

    let new_year_back = calendar(
        NEW_YORK_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:ny-back\r\n\
         SUMMARY:Evening Watch\r\n\
         DTSTART;TZID=America/New_York:20251231T210000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=DAILY;COUNT=2\r\n\
         EXDATE:20260101T020000Z\r\n\
         END:VEVENT\r\n",
    );
    let back_overrides = ical_to_event(&new_year_back)
        .unwrap()
        .recurrence_overrides
        .unwrap();
    assert_eq!(
        back_overrides.get("2025-12-31T21:00:00"),
        Some(&json!({"excluded": true})),
        "{back_overrides:?}"
    );

    // +14:00 vs -11:00 is a 25-hour offset difference across the date line.
    let date_line = calendar(
        &format!("{KIRITIMATI_VTIMEZONE}{NIUE_VTIMEZONE}"),
        "BEGIN:VEVENT\r\n\
         UID:date-line\r\n\
         SUMMARY:Pacific Check\r\n\
         DTSTART;TZID=/example.org/Plus14:20260115T110000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         EXDATE;TZID=/example.org/Minus11:20260121T100000\r\n\
         END:VEVENT\r\n",
    );
    let date_line_overrides = ical_to_event(&date_line)
        .unwrap()
        .recurrence_overrides
        .unwrap();
    assert_eq!(
        date_line_overrides.get("2026-01-22T11:00:00"),
        Some(&json!({"excluded": true})),
        "2026-01-21T10:00 (-11:00) = 21:00Z = 2026-01-22T11:00 (+14:00), got: {date_line_overrides:?}"
    );
}

#[test]
fn precedence_merges_utc_exdate_and_zoned_detached_event_under_one_key() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:merge-precedence\r\n\
         SUMMARY:Weekly\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         EXDATE:20260122T090000Z\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:merge-precedence\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20260122T100000\r\n\
         SUMMARY:Reinstated\r\n\
         DTSTART;TZID=Europe/Berlin:20260122T100000\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.len(),
        1,
        "same instant in UTC EXDATE and Berlin RECURRENCE-ID must share one key: {overrides:?}"
    );
    assert_eq!(
        overrides.get("2026-01-22T10:00:00"),
        Some(&json!({"title": "Reinstated"}))
    );
}

#[test]
fn windows_tzid_with_vtimezone_converts_utc_exdate() {
    let windows_vtz = "BEGIN:VTIMEZONE\r\n\
        TZID:W. Europe Standard Time\r\n\
        BEGIN:STANDARD\r\n\
        DTSTART:19701025T030000\r\n\
        RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n\
        TZOFFSETFROM:+0200\r\n\
        TZOFFSETTO:+0100\r\n\
        END:STANDARD\r\n\
        BEGIN:DAYLIGHT\r\n\
        DTSTART:19700329T020000\r\n\
        RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\n\
        TZOFFSETFROM:+0100\r\n\
        TZOFFSETTO:+0200\r\n\
        END:DAYLIGHT\r\n\
        END:VTIMEZONE\r\n";

    let ics = calendar(
        windows_vtz,
        "BEGIN:VEVENT\r\n\
         UID:win-tzid\r\n\
         SUMMARY:Exchange Weekly\r\n\
         DTSTART;TZID=\"W. Europe Standard Time\":20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         EXDATE:20260122T090000Z\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.time_zone.as_deref(), Some("Europe/Berlin"));
    let overrides = event.recurrence_overrides.expect("override map present");
    assert_eq!(
        overrides.get("2026-01-22T10:00:00"),
        Some(&json!({"excluded": true})),
        "{overrides:?}"
    );
}

#[test]
fn same_zone_date_only_floating_lowercase_z_and_missing_vtimezone_behave_safely() {
    // Lowercase 'z' on EXDATE converts just like uppercase 'Z'.
    let lowercase_z = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:lower-z\r\n\
         SUMMARY:Weekly\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         EXDATE:20260122T090000z\r\n\
         END:VEVENT\r\n",
    );
    assert!(
        ical_to_event(&lowercase_z)
            .unwrap()
            .recurrence_overrides
            .unwrap()
            .contains_key("2026-01-22T10:00:00")
    );

    // Same TZID without any VTIMEZONE stays untouched.
    let same_zone_no_vtz = calendar(
        "",
        "BEGIN:VEVENT\r\n\
         UID:same-zone\r\n\
         SUMMARY:Weekly\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         EXDATE;TZID=Europe/Berlin:20260122T100000\r\n\
         END:VEVENT\r\n",
    );
    assert!(
        ical_to_event(&same_zone_no_vtz)
            .unwrap()
            .recurrence_overrides
            .unwrap()
            .contains_key("2026-01-22T10:00:00")
    );

    // Missing VTIMEZONE falls back to the raw local digits rather than dropping the override.
    let missing_vtz = calendar(
        "",
        "BEGIN:VEVENT\r\n\
         UID:missing-vtz\r\n\
         SUMMARY:Weekly\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         EXDATE:20260122T090000Z\r\n\
         END:VEVENT\r\n",
    );
    assert_eq!(
        ical_to_event(&missing_vtz)
            .unwrap()
            .recurrence_overrides
            .unwrap()
            .get("2026-01-22T09:00:00"),
        Some(&json!({"excluded": true}))
    );

    // Date-only VALUE=DATE EXDATE is never shifted.
    let date_only = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:date-only\r\n\
         SUMMARY:All-Day\r\n\
         DTSTART;VALUE=DATE:20260115\r\n\
         DURATION:P1D\r\n\
         RRULE:FREQ=DAILY;COUNT=4\r\n\
         EXDATE;VALUE=DATE:20260117\r\n\
         END:VEVENT\r\n",
    );
    assert!(
        ical_to_event(&date_only)
            .unwrap()
            .recurrence_overrides
            .unwrap()
            .contains_key("2026-01-17T00:00:00")
    );

    // Floating series keeps floating EXDATE unchanged.
    let floating = calendar(
        "",
        "BEGIN:VEVENT\r\n\
         UID:floating\r\n\
         SUMMARY:Floating\r\n\
         DTSTART:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\n\
         EXDATE:20260122T100000\r\n\
         END:VEVENT\r\n",
    );
    assert!(
        ical_to_event(&floating)
            .unwrap()
            .recurrence_overrides
            .unwrap()
            .contains_key("2026-01-22T10:00:00")
    );
}

#[test]
fn read_occurrences_in_converts_utc_and_cross_zone_recurrence_id() {
    let utc_recid_doc = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:itip-occ-1\r\n\
         RECURRENCE-ID:20260122T090000Z\r\n\
         DTSTART;TZID=Europe/Berlin:20260122T100000\r\n\
         DURATION:PT1H\r\n\
         SUMMARY:Weekly\r\n\
         ATTENDEE;PARTSTAT=DECLINED:mailto:olga@example.com\r\n\
         END:VEVENT\r\n",
    );

    let in_berlin = read_occurrences_in(&utc_recid_doc, Some("Europe/Berlin")).unwrap();
    assert_eq!(in_berlin.len(), 1);
    assert_eq!(in_berlin[0].0, "2026-01-22T10:00:00");

    let in_utc = read_occurrences_in(&utc_recid_doc, Some("Etc/UTC")).unwrap();
    assert_eq!(in_utc.len(), 1);
    assert_eq!(in_utc[0].0, "2026-01-22T09:00:00");

    let without_zone = read_occurrences(&utc_recid_doc).unwrap();
    assert_eq!(without_zone.len(), 1);
    assert_eq!(without_zone[0].0, "2026-01-22T09:00:00");

    let berlin_recid_doc = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:itip-occ-2\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20260122T100000\r\n\
         DTSTART:20260122T090000Z\r\n\
         DURATION:PT1H\r\n\
         SUMMARY:Global\r\n\
         END:VEVENT\r\n",
    );
    let to_utc = read_occurrences_in(&berlin_recid_doc, Some("Etc/UTC")).unwrap();
    assert_eq!(to_utc.len(), 1);
    assert_eq!(to_utc[0].0, "2026-01-22T09:00:00");
}

#[test]
fn roundtrip_emits_converted_overrides_in_series_zone() {
    let ics = calendar(
        BERLIN_VTIMEZONE,
        "BEGIN:VEVENT\r\n\
         UID:rt-1\r\n\
         SUMMARY:Weekly\r\n\
         DTSTART;TZID=Europe/Berlin:20260115T100000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=5\r\n\
         EXDATE:20260122T090000Z\r\n\
         RDATE:20260125T090000Z\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:rt-1\r\n\
         RECURRENCE-ID:20260129T090000Z\r\n\
         SUMMARY:Special Edition\r\n\
         DTSTART;TZID=Europe/Berlin:20260129T100000\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n",
    );

    let event = ical_to_event(&ics).unwrap();
    let exported = event_to_ical(&event);
    assert!(
        exported.contains("EXDATE;TZID=Europe/Berlin:20260122T100000"),
        "{exported}"
    );
    assert!(
        exported.contains("RDATE;TZID=Europe/Berlin:20260125T100000"),
        "{exported}"
    );
    assert!(
        exported.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260129T100000"),
        "{exported}"
    );
}
