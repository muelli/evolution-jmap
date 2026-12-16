// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The per-event colour: RFC 8984 Section 4.2.11's `color` and RFC 7986
//! Section 5.9's `COLOR`, in both directions.

use jmap_ical::event::CSS3_COLOR_NAMES;
use jmap_ical::{event_to_ical, ical_to_event, maps_recurrence_override};
use jmap_proto::calendars::CalendarEvent;
use proptest::prelude::*;

fn coloured(color: &str) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Sprint planning".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.color = Some(color.to_owned());
    event
}

fn with_color(line: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:c1\r\nDTSTART:20260115T120000Z\r\n{line}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn color_lines(ics: &str) -> Vec<&str> {
    ics.lines()
        .filter(|line| line.starts_with("COLOR"))
        .collect()
}

#[test]
fn a_css3_colour_name_is_written_as_color() {
    let ics = event_to_ical(&coloured("turquoise"));

    assert_eq!(color_lines(&ics), ["COLOR:turquoise"], "{ics}");
}

#[test]
fn a_color_line_is_read_as_the_event_colour() {
    let event = ical_to_event(&with_color("COLOR:turquoise\r\n")).expect("parses");

    assert_eq!(event.color.as_deref(), Some("turquoise"));
}

#[test]
fn a_colour_name_survives_the_round_trip_in_its_own_case() {
    for name in ["maroon", "DarkSlateGray", "lightgoldenrodyellow"] {
        let back = ical_to_event(&event_to_ical(&coloured(name))).expect("parses");
        assert_eq!(back.color.as_deref(), Some(name));
    }
}

#[test]
fn a_value_that_is_no_css3_name_crosses_in_neither_direction() {
    for value in [
        "#336699",
        "#abc",
        "rgb(1,2,3)",
        "rebeccapurple",
        "",
        "dark blue",
    ] {
        let ics = event_to_ical(&coloured(value));
        assert!(color_lines(&ics).is_empty(), "{value:?} drawn: {ics}");

        let read = ical_to_event(&with_color(&format!("COLOR:{value}\r\n"))).expect("parses");
        assert_eq!(read.color, None, "{value:?} read");
        assert!(!read.extra.contains_key("color"));
    }
}

#[test]
fn an_edited_instance_inherits_the_series_colour_and_patches_no_colour() {
    let mut event = coloured("teal");
    event.recurrence_rule = serde_json::from_value(serde_json::json!({
        "@type": "RecurrenceRule", "frequency": "daily", "count": 3
    }))
    .ok();
    event.recurrence_overrides = Some(
        [(
            "2026-01-16T13:00:00".to_owned(),
            serde_json::json!({"title": "Moved"}),
        )]
        .into(),
    );
    let ics = event_to_ical(&event);
    assert_eq!(color_lines(&ics), ["COLOR:teal", "COLOR:teal"], "{ics}");

    let back = ical_to_event(&ics).expect("parses");
    assert_eq!(back.color.as_deref(), Some("teal"));
    let overrides = back.recurrence_overrides.expect("overrides");
    assert_eq!(
        overrides["2026-01-16T13:00:00"],
        serde_json::json!({"title": "Moved"})
    );
}

fn daily_teal(overrides: serde_json::Value) -> CalendarEvent {
    let mut event = coloured("teal");
    event.recurrence_rule = serde_json::from_value(serde_json::json!({
        "@type": "RecurrenceRule", "frequency": "daily", "count": 3
    }))
    .ok();
    event.recurrence_overrides = serde_json::from_value(overrides).ok();
    event
}

fn occurrence_with(line: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:c1\r\nDTSTART:20260115T120000Z\r\nDURATION:PT1H\r\n\
         RRULE:FREQ=DAILY;COUNT=3\r\nCOLOR:teal\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:c1\r\nRECURRENCE-ID:20260116T120000Z\r\n\
         DTSTART:20260116T120000Z\r\nDURATION:PT1H\r\n{line}END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

#[test]
fn an_occurrence_with_its_own_colour_is_read_as_a_colour_override() {
    let event = ical_to_event(&occurrence_with("COLOR:crimson\r\n")).expect("parses");

    assert_eq!(event.color.as_deref(), Some("teal"));
    assert_eq!(
        event.recurrence_overrides.expect("overrides")["2026-01-16T12:00:00"],
        serde_json::json!({"color": "crimson"})
    );
}

#[test]
fn an_occurrence_without_the_series_colour_clears_it() {
    let event = ical_to_event(&occurrence_with("")).expect("parses");

    assert_eq!(
        event.recurrence_overrides.expect("overrides")["2026-01-16T12:00:00"],
        serde_json::json!({"color": null})
    );
}

#[test]
fn a_colour_override_is_written_on_the_occurrence_alone() {
    let overrides = serde_json::json!({"2026-01-16T13:00:00": {"color": "crimson"}});
    let event = daily_teal(overrides.clone());
    assert!(maps_recurrence_override(
        &event,
        "2026-01-16T13:00:00",
        &overrides["2026-01-16T13:00:00"]
    ));

    let ics = event_to_ical(&event);
    assert_eq!(color_lines(&ics), ["COLOR:teal", "COLOR:crimson"], "{ics}");
    let back = ical_to_event(&ics).expect("parses");
    assert_eq!(back.recurrence_overrides, event.recurrence_overrides);
}

#[test]
fn a_colour_override_that_is_no_css3_name_is_refused() {
    for value in [
        serde_json::json!("#336699"),
        serde_json::json!("rebeccapurple"),
        serde_json::json!(1),
    ] {
        let patch = serde_json::json!({"color": value});
        let event = daily_teal(serde_json::json!({"2026-01-16T13:00:00": patch}));
        assert!(
            !maps_recurrence_override(&event, "2026-01-16T13:00:00", &patch),
            "{patch}"
        );
    }
    let cleared = serde_json::json!({"color": null});
    let event = daily_teal(serde_json::json!({"2026-01-16T13:00:00": cleared}));
    assert!(maps_recurrence_override(
        &event,
        "2026-01-16T13:00:00",
        &cleared
    ));
}

proptest! {
    #[test]
    fn any_css3_name_in_any_case_round_trips(
        index in 0..CSS3_COLOR_NAMES.len(),
        upper in prop::collection::vec(any::<bool>(), 20),
    ) {
        let name: String = CSS3_COLOR_NAMES[index]
            .chars()
            .zip(upper.iter().cycle())
            .map(|(c, up)| if *up { c.to_ascii_uppercase() } else { c })
            .collect();
        let ics = event_to_ical(&coloured(&name));
        let back = ical_to_event(&ics).expect("parses");
        prop_assert_eq!(back.color.as_deref(), Some(name.as_str()));
        prop_assert_eq!(event_to_ical(&back), ics);
    }
}
