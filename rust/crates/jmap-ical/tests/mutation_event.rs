/*
 * SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

use jmap_proto::calendars::CalendarEvent;
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn fold_overlong_lines_exact_boundary_and_continuation_budget() {
    // RFC 5545 Section 3.1: lines should not exceed 75 octets.
    // Lines are split by CRLF followed by a space.

    // Line 1 is 80 bytes and needs folding.
    // Line 2 is 75 bytes and must not fold.
    let line1 = format!("SUMMARY:{}", "A".repeat(72));
    let line2 = format!("DESCRIPTION:{}", "B".repeat(63));
    let input = format!("{line1}\r\n{line2}");
    let folded = jmap_ical::event::fold_overlong_lines(input);
    let lines: Vec<&str> = folded.split("\r\n").collect();

    // Line 1 folds into 75 bytes followed by a 6-byte continuation line.
    assert_eq!(lines[0].len(), 75);
    assert_eq!(lines[0], &line1[..75]);
    assert_eq!(lines[1], format!(" {}", &line1[75..]));
    assert_eq!(lines[1].len(), 6);

    // Line 2 remains one line of 75 bytes.
    assert_eq!(lines[2], line2);
    assert_eq!(lines[2].len(), 75);
    assert_eq!(lines.len(), 3);

    // Multi-continuation line fold with 200 octets.
    // Line 1 has 75 octets, line 2 has 75 octets, line 3 has remaining octets.
    let long_line = format!("NOTE:{}", "C".repeat(195));
    let folded_long = jmap_ical::event::fold_overlong_lines(long_line);
    let long_lines: Vec<&str> = folded_long.split("\r\n").collect();

    assert_eq!(long_lines[0].len(), 75);
    assert_eq!(long_lines[1].len(), 75);
    assert!(long_lines[1].starts_with(' '));
    assert_eq!(long_lines[2].len(), 1 + (200 - 75 - 74));
    assert!(long_lines[2].starts_with(' '));
    assert_eq!(long_lines.len(), 3);
}

#[test]
fn modified_instance_inherits_use_default_alerts_suppressing_alarms() {
    // RFC 8984 Section 4.5.1: `useDefaultAlerts` on the series suppresses instance `VALARM`.
    let mut alerts = BTreeMap::new();
    alerts.insert(
        "alert1".to_string(),
        json!({
            "@type": "Alert",
            "trigger": {
                "@type": "OffsetTrigger",
                "offset": "-PT15M",
                "relativeTo": "start"
            },
            "action": "display"
        }),
    );

    let mut overrides = BTreeMap::new();
    overrides.insert(
        "2026-06-02T10:00:00".to_string(),
        json!({
            "title": "Modified Instance"
        }),
    );

    let event = {
        let mut event_out = CalendarEvent::default();
        event_out.id = Some("ev1".into());
        event_out.uid = Some("uid1".into());
        event_out.title = Some("Series".into());
        event_out.start = Some("2026-06-01T10:00:00".into());
        event_out.duration = Some("PT1H".into());
        event_out.use_default_alerts = Some(true);
        event_out.alerts = Some(alerts);
        event_out.recurrence_overrides = Some(overrides);
        event_out
    };

    let ics = jmap_ical::event::event_to_ical(&event);
    assert!(
        !ics.contains("BEGIN:VALARM"),
        "VALARM must be suppressed when use_default_alerts is true:\n{ics}"
    );
}

#[test]
fn unfold_folded_component_structure_delimiters() {
    // RFC 5545 Section 3.1: content lines may be folded across delimiters.
    let ics = concat!(
        "BEGIN:VCALENDAR\r\n",
        "BEGIN:VEVE\r\n",
        " NT\r\n",
        "UID:folded-end\r\n",
        "DTSTART:20260101T100000\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let event = jmap_ical::event::ical_to_event(ics).expect("parse with folded BEGIN line");
    assert_eq!(event.id.as_ref().map(|id| id.as_str()), Some("folded-end"));
}

#[test]
fn read_definition_refuses_vtimezone_with_no_observances() {
    // RFC 5545 Section 3.6.5: `VTIMEZONE` requires `TZID` and at least one observance.
    let ics = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:/CustomEmptyZone\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:empty-zone-test\r\n",
        "DTSTART;TZID=/CustomEmptyZone:20260601T100000\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let calendar = jmap_ical::event::parse_ical(ics).expect("parse");
    let vtimezone = calendar
        .components
        .iter()
        .find(|c| c.component_type.as_str().eq_ignore_ascii_case("VTIMEZONE"))
        .expect("vtimezone");
    assert_eq!(
        jmap_ical::event::read_definition(vtimezone, &calendar.components),
        None,
        "read_definition must return None when VTIMEZONE has no observances"
    );
}

#[test]
fn read_vevent_resolves_vtimezone_by_location_name_for_until_offset() {
    // RFC 5545 Section 3.6.5: resolve `VTIMEZONE` by `X-LIC-LOCATION` for `UNTIL` adjustment.
    let ics_berlin = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:/CustomZoneBerlin\r\n",
        "X-LIC-LOCATION:Europe/Berlin\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "DTSTART:19700329T020000\r\n",
        "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "DTSTART:19701025T030000\r\n",
        "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:until-offset-test-1\r\n",
        "DTSTART;TZID=/freeassociation.sourceforge.net/Europe/Berlin:20260115T130000\r\n",
        "RRULE:FREQ=WEEKLY;UNTIL=20260331T120000Z\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let event1 = jmap_ical::event::ical_to_event(ics_berlin).expect("parse berlin");
    let rule1 = event1.recurrence_rule.as_ref().expect("rule exists");
    assert_eq!(
        rule1.until.as_deref(),
        Some("2026-03-31T14:00:00"),
        "UNTIL must be adjusted by observance offset for alias zone"
    );

    // Match `DTSTART` by property `TZID` with multiple timezones present.
    let ics_multi = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:/CustomZoneTokyo\r\n",
        "X-LIC-LOCATION:Asia/Tokyo\r\n",
        "BEGIN:STANDARD\r\n",
        "TZOFFSETFROM:+0900\r\n",
        "TZOFFSETTO:+0900\r\n",
        "TZNAME:JST\r\n",
        "DTSTART:19700101T000000\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:/CustomZoneBerlin\r\n",
        "X-LIC-LOCATION:Europe/Berlin\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "DTSTART:19700329T020000\r\n",
        "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "DTSTART:19701025T030000\r\n",
        "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:until-offset-test-2\r\n",
        "DTSTART;TZID=Europe/Berlin:20260115T130000Z\r\n",
        "RRULE:FREQ=WEEKLY;UNTIL=20260331T120000Z\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let event2 = jmap_ical::event::ical_to_event(ics_multi).expect("parse multi");
    let rule2 = event2.recurrence_rule.as_ref().expect("rule exists");
    assert_eq!(
        rule2.until.as_deref(),
        Some("2026-03-31T14:00:00"),
        "UNTIL must match Europe/Berlin via tzid when time_zone is UTC"
    );
}

#[test]
fn date_time_digits_rejects_overlong_date_components() {
    // RFC 5545 Section 3.3.4: dates require exactly 8 digits (`YYYYMMDD`).
    assert_eq!(
        jmap_ical::event::date_time_digits("202601015T120000"),
        None,
        "9-digit date must be rejected"
    );
    assert_eq!(
        jmap_ical::event::to_local_date_time("202601015T120000"),
        None,
        "9-digit date must not convert to local date-time"
    );
}

#[test]
fn to_nday_parses_multi_digit_ordinals() {
    // RFC 5545 Section 3.3.10 / RFC 8984 Section 4.3.3:
    // BYDAY tokens may have 3-digit ordinals (e.g. 100th occurrence in yearly rule).
    let pos = jmap_ical::event::to_nday("100MO");
    assert_eq!(pos.day, "mo");
    assert_eq!(pos.nth_of_period, Some(100));

    let neg = jmap_ical::event::to_nday("-100SU");
    assert_eq!(neg.day, "su");
    assert_eq!(neg.nth_of_period, Some(-100));

    let explicit_plus = jmap_ical::event::to_nday("+53TU");
    assert_eq!(explicit_plus.day, "tu");
    assert_eq!(explicit_plus.nth_of_period, Some(53));
}

#[test]
fn drawn_conference_rejects_non_object_features() {
    let mut locations = BTreeMap::new();
    locations.insert(
        "v1".to_string(),
        json!({
            "@type": "Location",
            "uri": "https://meet.example.com/test",
            "features": "audio-video"
        }),
    );
    let mut event = CalendarEvent::default();
    event.id = Some("ev1".into());
    event.uid = Some("uid1".into());
    event.start = Some("2026-06-01T10:00:00".into());
    event.duration = Some("PT1H".into());
    event.locations = Some(locations);

    let ics = jmap_ical::event::event_to_ical(&event);
    assert!(
        !ics.contains("CONFERENCE"),
        "conference with non-object features must not emit CONFERENCE line"
    );
}

#[test]
fn drawn_alarm_rejects_non_offset_trigger() {
    let mut alerts = BTreeMap::new();
    alerts.insert(
        "alert1".to_string(),
        json!({
            "@type": "Alert",
            "trigger": {
                "@type": "CustomTrigger",
                "offset": "-PT15M"
            },
            "action": "display"
        }),
    );
    let mut event = CalendarEvent::default();
    event.id = Some("ev1".into());
    event.uid = Some("uid1".into());
    event.start = Some("2026-06-01T10:00:00".into());
    event.duration = Some("PT1H".into());
    event.alerts = Some(alerts);

    let ics = jmap_ical::event::event_to_ical(&event);
    assert!(
        !ics.contains("BEGIN:VALARM"),
        "non-OffsetTrigger alert must not emit VALARM"
    );
}

#[test]
fn participant_sort_key_handles_large_suffix_without_overflow() {
    // When a participant key ends with digits exceeding usize::MAX,
    // participant_sort_key falls back to returning the key without panic.
    let mut participants = BTreeMap::new();
    participants.insert(
        "p1".to_string(),
        json!({
            "@type": "Participant",
            "calendarAddress": "mailto:first@example.com",
            "roles": { "attendee": true }
        }),
    );
    participants.insert(
        "p99999999999999999999999999999999999999".to_string(),
        json!({
            "@type": "Participant",
            "calendarAddress": "mailto:overflow@example.com",
            "roles": { "attendee": true }
        }),
    );
    let mut event = CalendarEvent::default();
    event.id = Some("ev1".into());
    event.uid = Some("uid1".into());
    event.start = Some("2026-06-01T10:00:00".into());
    event.duration = Some("PT1H".into());
    event.participants = Some(participants);

    let ics = jmap_ical::event::event_to_ical(&event);
    assert!(ics.contains("mailto:overflow@example.com"));
}

#[test]
fn itip_of_emits_custom_time_zone_vtimezone_component() {
    // RFC 5545 3.2.19: iTIP messages with custom time zones must include VTIMEZONE components.
    let mut zones = BTreeMap::new();
    zones.insert(
        "/Custom/Zone".to_string(),
        json!({
            "@type": "TimeZone",
            "tzId": "/Custom/Zone",
            "standard": [{
                "@type": "TimeZoneRule",
                "start": "1970-01-01T00:00:00",
                "offsetFrom": "+01:00",
                "offsetTo": "+01:00"
            }]
        }),
    );
    let mut event = CalendarEvent::default();
    event.id = Some("ev1".into());
    event.uid = Some("uid1".into());
    event.start = Some("2026-06-01T10:00:00".into());
    event.duration = Some("PT1H".into());
    event.time_zone = Some("/Custom/Zone".into());
    event.time_zones = Some(zones);

    let comp = jmap_ical::event::instance_calendar(&event, "REQUEST", "2026-06-01T10:00:00");
    let itip = comp.to_ics();
    assert!(
        itip.contains("BEGIN:VTIMEZONE"),
        "iTIP message must include custom VTIMEZONE definition"
    );
    assert!(
        itip.contains("TZID:/Custom/Zone"),
        "iTIP message must reference custom TZID"
    );
}

#[test]
fn dated_supports_unmodeled_property_names() {
    let entry = jmap_ical::event::dated("X-CUSTOM-DATE", &["20260101T120000".into()], false, None);
    assert_eq!(
        entry.name,
        calcard::icalendar::ICalendarProperty::Other("X-CUSTOM-DATE".into())
    );
}

#[test]
fn parse_ical_handles_unexpected_closing_delimiter() {
    // END delimiter with no preceding BEGIN returns nesting mismatch error.
    let ics = "END:VEVENT\r\n";
    let res = jmap_ical::event::parse_ical(ics);
    assert!(res.is_err());
}

#[test]
fn entry_text_and_param_text_variant_coverage() {
    let ics = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "CALSCALE:GREGORIAN\r\n",
        "METHOD:REQUEST\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:variant-test\r\n",
        "DTSTART:20260101T100000\r\n",
        "ATTENDEE;SCHEDULE-AGENT=SERVER;SCHEDULE-FORCE-SEND=TRUE;CUTYPE=INDIVIDUAL:mailto:user@example.com\r\n",
        "X-CUSTOM;X-BOOL=FALSE;X-URI=https://example.com;FBTYPE=BUSY-TENTATIVE;RELTYPE=PARENT;VALUE=DATE-TIME;LINKREL=ALTERNATE:test-value\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let cal = jmap_ical::event::parse_ical(ics).expect("parse cal");
    let cal_comp = &cal.components[0];
    for entry in &cal_comp.entries {
        let _ = jmap_ical::event::entry_text(entry);
    }
    let vevent = cal
        .components
        .iter()
        .find(|c| c.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
        .expect("vevent");
    for entry in &vevent.entries {
        let _ = jmap_ical::event::entry_text(entry);
        for param in &entry.params {
            let _ = jmap_ical::event::param_text(&param.value);
        }
    }
}

#[test]
fn normalize_keyword_collapses_consecutive_spaces() {
    assert_eq!(
        jmap_ical::event::normalize_keyword("hello   world"),
        "hello world"
    );
    assert_eq!(
        jmap_ical::event::normalize_keyword("  leading  and   trailing  "),
        "leading and trailing"
    );
}

#[test]
fn participant_cn_whitespace_only_is_omitted() {
    // When CN parameter on ORGANIZER is whitespace-only, name is omitted.
    let ics = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:cn-space-test\r\n",
        "DTSTART:20260101T100000\r\n",
        "ORGANIZER;CN=\"   \":mailto:organizer@example.com\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let event = jmap_ical::event::ical_to_event(ics).expect("parse ics");
    let participants = event.participants.as_ref().expect("participants");
    let organizer = participants
        .values()
        .find(|p| {
            p.get("calendarAddress").and_then(|v| v.as_str())
                == Some("mailto:organizer@example.com")
        })
        .expect("organizer participant");
    assert_eq!(organizer.get("name"), None);
}

#[test]
fn timestamp_conversions_edge_cases() {
    // from_utc_date_time requires exactly 16 bytes (15 local + 'Z') with 'T' at index 8.
    assert_eq!(jmap_ical::event::from_utc_date_time("20260101Z"), None);
    assert_eq!(
        jmap_ical::event::from_utc_date_time("20260101_120000Z"),
        None
    );

    // instance_shows_without_time returns true when id cannot convert to ical date time.
    let event = CalendarEvent::default();
    assert!(jmap_ical::event::instance_shows_without_time(
        &event,
        "not-a-date",
        &json!({})
    ));
}

#[test]
fn resolve_canonical_time_zone_rejects_unknown_prefix_path() {
    assert_eq!(
        jmap_ical::event::resolve_canonical_time_zone("/prefix/NonExistent/Area/Zone"),
        None
    );
}
